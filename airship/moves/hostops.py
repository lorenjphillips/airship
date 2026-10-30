"""Idempotent host operations and autonomous export, prepare and commit jobs."""
from __future__ import annotations

import json
import copy
import os
import shutil
from pathlib import Path
from typing import TYPE_CHECKING

from .. import errors, paths, store, util
from ..core import decisions, history, placement, state, units
from ..host import procs, tmux
from ..model import PaneView, Unit, UnitSpec
from ..runtimes import get as _runtime
from ..repo.worktree import _digest as _workspace_digest
from . import checks, deps, facts, freeze, prompt, records, stream, workspace

if TYPE_CHECKING:
    import argparse
    from ..context import Ctx

OPS = ("check-source", "check-dest", "reserve", "export", "send", "recv", "prepare", "fence", "commit", "release", "finalize", "abort", "rollback", "cancel", "show", "units", "gc")
_JOBS = {"export": "src", "prepare": "dst", "commit": "dst"}
_TARGETS = {"export": ("snapshotted", "committing", "released"),
            "prepare": ("prepared", "starting", "verified", "live", "committed"),
            "commit": ("live", "committed")}


def _ctx():
    from .. import config, inventory
    from ..context import Ctx
    from ..framework import loader
    from ..core import policy
    cfg = config.load()
    return Ctx(cfg=cfg, host_id=inventory.self_id(cfg), loaders={
        "host": lambda c: inventory.get(c.cfg, c.host_id),
        "fw": lambda c: loader.load(c.cfg), "caller": lambda c: policy.caller(c.cfg)})


def _require(move_id, side):
    rec = records.load(move_id, side)
    if not rec:
        raise errors.not_found(f"no {side} move {move_id}", "move_not_found")
    return rec


def _persist(rec, phase=None):
    if phase:
        records._phase(rec, phase)
        records.append_event(rec["id"], {"host": rec.get("host"), "phase": phase,
                                        "status": "info", "msg": phase})
    records.save(rec["id"], rec["side"], rec)
    name = rec.get("name")
    lease = state.leased(name) if name else None
    if lease and lease.get("move_id") == rec["id"]:
        state.lease(name, rec["id"], "source" if rec["side"] == "src" else "dest", phase or rec["state"])
    if phase:
        records._fault(phase)


def _view(u):
    if u.in_place:
        server = next((s for s in tmux.watched() if s.name == u.server or s.socket_path == u.socket), None)
        if server is None:
            raise errors.not_found("adopted pane server disappeared", "pane_not_found")
    else:
        server = tmux.managed()
    row = server.pane(u.pane_id) if u.pane_id else None
    tree = procs.proc_tree(row.pane_pid or 0, procs.proc_table()) if row else []
    return server, PaneView(row=row, procs=tree, capture=server.capture) if row else None


def _lease_source(ctx, move_id, args):
    rec = records.load(move_id, "src")
    if rec:
        return rec
    name = args.get("unit") or (args.get("spec") or {}).get("name")
    adopt_from = (args.get("spec") or {}).get("adopt_from")
    if adopt_from:
        from ..core import adopt
        u = adopt.adopt(ctx, adopt_from, name=name, mode="in_place")
    else:
        u = units.find(name)
    st = state.get(name) or {}
    spec = store.read_json(paths.unit_dir(name) / "spec.json", {})
    spec.update(args.get("spec") or {})
    spec.setdefault("name", name)
    for key in ("runtime", "role", "kind", "caps", "provider", "model", "effort", "ctx_limit", "ctx_limit_source", "context_snapshot", "framework",
                "session_id", "owns_worktree", "branch_created", "in_place"):
        value = st.get(key, u.to_json().get(key))
        if value is not None:
            spec[key] = value
    spec.setdefault("cwd", u.dir)
    spec["source_host"] = ctx.host_id
    rec = records._new(move_id, "src", "leased", name=name, unit=name, host=ctx.host_id,
                       source=ctx.host_id, to=args["to"], spec=spec, state_snapshot=st, source_facts=args.get("source_facts", {}),
                       from_env=args.get("source_facts", {}).get("from_env", {}), opts=args.get("opts", {}),
                       when=args.get("opts", {}).get("when", "idle"), note=args.get("opts", {}).get("note"),
                       leave=args.get("opts", {}).get("leave", []), report=args.get("report", {}),
                       dest_check=args.get("dest_check"),
                       self_heal_min=records._options(ctx).get("self_heal_min", 30))
    if args.get("driver"):
        records._renew(rec, args["driver"])
    state.lease(name, move_id, "source", "quiesce")
    _persist(rec, "quiesce")
    return rec


def _reserve(ctx, move_id, args):
    rec = records.load(move_id, "dst")
    if rec:
        return rec
    spec = args.get("spec") or {}
    opts = args.get("opts") or {}
    name = opts.get("rename") or spec["name"]
    ttl = int(records._options(ctx).get("reservation_ttl_s", 7200))
    with store.locked(paths.state_dir() / "placement.lock"):
        landing = args.get("report", {}).get("plan", {}).get("workspace", {}).get("lands_at")
        for held in placement._reservations():
            if held.get("move_id") != move_id and held.get("name") == name:
                raise errors.refused("destination name is reserved by another move", "preflight_failed",
                                     hint="use --rename NEW")
        if state.get(name):
            raise errors.refused("destination name is already in use", "preflight_failed", hint="use --rename NEW")
        if landing and any((other := records.load(mid, "dst")) and other.get("landing_path") == landing
                           and other.get("state") in ("reserved", "staged", "prepared", "starting")
                           and other.get("expires_at", util.now() + ttl) > util.now()
                           for mid in records._ids("dst") if mid != move_id):
            raise errors.refused("destination path is reserved by another move", "preflight_failed")
        reservation = placement.reserve(ctx, ctx.host_id, role=spec.get("role"),
                                        weight=spec.get("weight"), name=name, ttl_s=ttl, move_id=move_id)
        rec = records._new(move_id, "dst", "reserved", name=name, unit=spec["name"], host=ctx.host_id,
                           source=args["source"], to=ctx.host_id, spec=spec, opts=opts, note=opts.get("note"),
                           reservation=reservation, ttl_s=ttl, expires_at=util.now() + ttl,
                           landing_path=landing,
                           created_paths=[], report=args.get("report", {}),
                           source_facts=args.get("source_facts", {}))
        # `created` is the creation timestamp; created[] from the wire lives in created_paths
        # until prepare replaces it with the cleanup ledger, preserving started_at separately.
        rec["started_at"] = rec["created"]
        rec["created_at"] = rec["created"]
        rec["created"] = []
        _persist(rec, "reserve")
    return rec


def _fast_dest(ctx, rec):
    # Only the controller contacts D. Its fresh check travels with each export poll.
    proof = rec.get("dest_check") or {}
    if proof.get("to") != rec["to"] or util.now() - proof.get("ts", 0) >= 60:
        return False
    bad = [c for c in proof.get("checks", []) if c.get("level") == "fail"]
    if bad:
        raise errors.refused((bad[0].get("detail") or bad[0].get("title") or "destination recheck failed"), "preflight_failed",
                             details={"checks": bad})
    return True


def _handoff(rec, rt, u, server, pv, obs):
    strategy = rec.get("report", {}).get("plan", {}).get("session", {}).get("strategy") or rec.get("opts", {}).get("carry")
    if strategy != "handoff" or rec["spec"].get("kind", "session") != "session":
        return ""
    path = paths.unit_dir(u.name) / "handoff.md"
    attempt = rec.get("handoff_requested_at")
    if attempt is not None:
        if path.is_file() and path.stat().st_mtime >= attempt and not rt.idle_reason(obs, pv):
            return ""
        if util.now_f() - attempt >= 300:
            raise errors.not_ready("move handoff was not completed within five minutes", "idle_timeout",
                                   hint="finish the handoff, then retry the move")
        return "waiting for the move handoff"
    view = PaneView(row=copy.copy(pv.row), procs=pv.procs, capture=pv.capture)
    view.row.tags = {k: v for k, v in pv.row.tags.items() if k != "move"}
    why = rt.ready_for_input(view, {**(state.get(u.name) or {}), "move": None, "move_id": None}, obs)
    if why:
        return why
    rec["handoff_requested_at"] = util.now_f()
    _persist(rec)
    rt.send(server, u.pane_id, rt.refresh_text(
        f"airship is moving this session. Write your handoff to {path} now "
        "(in-flight work, open decisions, and the next step), then end your turn. Do not clear context."))
    return "waiting for the move handoff"


def _export(ctx, move_id):
    timeout = float(records._options(ctx).get("idle_wait_s", 14400))
    end = util.monotonic() + timeout
    while True:
        with records.move_lock(move_id):
            rec = _require(move_id, "src")
            if rec["state"] in _TARGETS["export"]:
                return rec
            if rec["state"] not in ("leased", "quiescing", "frozen"):
                raise errors.refused("source export was cancelled or rolled back", "past_freeze")
            if rec["state"] == "frozen":
                # Older/partially written freeze records can precede the stop proof.
                # Never infer that proof from the state name or enter snapshot blindly.
                reason = ""
                if any(procs.pid_alive(pid) for pid in rec.get("stopped_processes", [])):
                    reason = "source process is still running"
                if rec["spec"].get("runtime"):
                    from ..runtimes.base import SessionRef
                    ref = SessionRef.from_json(rec.get("session_ref") or {"id": rec["spec"].get("session_id")})
                    reason = _runtime(rec["spec"]["runtime"]).session_quiescent(ref) or reason
                if not rec.get("source_stopped_at"):
                    reason = reason or "freeze has no confirmed source stop"
                if reason:
                    raise errors.refused(f"{rec['name']}: {reason}", "preflight_failed",
                                         hint=f"airship move rollback {move_id}")
                break
            if rec["state"] == "leased":
                records.transition(rec, "quiescing")
                _persist(rec, "quiesce")
            u = units.find(rec["name"])
            server, pv = _view(u)
            if (not pv or pv.row.pane_dead) and rec.get("freeze_intent_at"):
                if freeze.kill_and_confirm(rec.get("stopped_processes", [])):
                    raise errors.AirshipError("frozen", "source has surviving processes after freeze",
                                              hint=f"airship move resume {move_id}")
                rec["source_stopped_at"] = util.now()
                if rec["spec"].get("runtime"):
                    from ..runtimes.base import SessionRef
                    ref = SessionRef.from_json(rec.get("session_ref") or {"id": rec["spec"].get("session_id")})
                    why = _runtime(rec["spec"]["runtime"]).session_quiescent(ref)
                    if why:
                        records.transition(rec, "frozen")
                        _persist(rec)
                        raise errors.refused(f"{rec['name']}: {why}", "preflight_failed",
                                             hint="stop any other process driving this session, then retry the move")
                records.transition(rec, "frozen")
                rec["frozen_at"] = util.now()
                rec["decisions"] = decisions.park(u.name, move_id)
                _persist(rec, "snapshot")
                break
            if not pv or pv.row.pane_dead:
                rec["outcome"] = "finished"
                records.transition(rec, "cancelled")
                state.release_lease(rec["name"])
                _persist(rec)
                return rec
            sf = facts.source_facts(ctx, rec["name"], {**rec.get("opts", {}), "move_id": move_id})
            cs = checks.apply_leave(checks.run_source(sf, rec.get("opts", {})), rec.get("leave", []))
            hard = [c for c in cs if c.level in ("fail", "wait") and c.id not in (
                "unit.not_moving", "not_moving", "shared.idle", "idle")]
            rt = _runtime(u.runtime) if u.runtime else None
            obs = rt.observe(pv, state.get(u.name) or {}, {}) if rt else None
            why = rt.idle_reason(obs, pv) if rt and rec.get("when") != "now" else ""
            if not hard and rt:
                why = _handoff(rec, rt, u, server, pv, obs) or why
            if not hard and not why and _fast_dest(ctx, rec) is False:
                why = "waiting for the controller's destination recheck"
            if not hard and not why:
                if rec.get("when") == "now" and rt and obs and obs.turn_active:
                    rt.interrupt(server, u.pane_id)
                    util.sleep(4)
                    rec["interrupted"] = True
                # Intent is durable before kill, so a crash between kill and the frozen write
                # cannot misclassify a dead pane as a unit that finished normally.
                if rt:
                    ref = rt.session_ref(u, pv)
                    rec["session_ref"] = ref.to_json()
                    rec["spec"]["session_id"] = ref.id
                    rec["spec"]["last_step"] = rt.last_step(ref.files[0] if ref.files else None)
                current = freeze._pane_unit(rec["spec"], u, pv.row)
                classified = freeze.classify(procs.proc_table(), current)
                if classified.get("hard_wait") or classified.get("irreversible"):
                    raise errors.not_ready("source acquired a hard wait before freeze", "blocked_wait")
                if rt and not classified.get("agent"):
                    raise errors.refused(
                        f"{u.name}: cannot identify a runtime process to stop; source unit is untouched and still running",
                        "preflight_failed", hint="reparent the adopted session with airship adopt <pane> --reparent, then retry the move")
                previous_freeze = bool(rec.get("freeze_intent_at"))
                rec["freeze_intent_at"] = rec.get("freeze_intent_at") or util.now()
                _persist(rec, "freeze")
                server.set_window_opts(pv.row.target, {"remain-on-exit": "on"}) if not u.in_place else None
                pids = []
                for key in ("agent", "children", "strays"):
                    if key == "strays" and not rec["spec"].get("owns_worktree"):
                        continue
                    for p in classified.get(key, []):
                        pid = p.get("pid") if isinstance(p, dict) else p
                        if pid and int(pid) not in pids:
                            pids.append(int(pid))
                if any(p in procs.ancestors(os.getpid(), pv.procs) or p == os.getpid() for p in pids):
                    raise errors.refused("freeze would stop the driver", "preflight_failed")
                rec["stopped_processes"] = pids
                _persist(rec)
                survivors = freeze.kill_and_confirm(pids)
                if rec["spec"].get("owns_worktree") and not survivors:
                    strays = freeze.strays(current, procs.proc_table())
                    if strays:
                        rec["stopped_processes"] = list(dict.fromkeys(pids + strays))
                        _persist(rec)
                        survivors = freeze.kill_and_confirm(strays)
                row = server.pane(u.pane_id)
                if not previous_freeze and pids and set(survivors) == set(pids) and row and not row.pane_dead:
                    # Nothing stopped. Keep this exact source process instead of
                    # escalating a refused stop into a destructive rollback/restart.
                    rec.pop("freeze_intent_at", None)
                    rec["stopped_processes"] = []
                    _persist(rec)
                    raise errors.refused(
                        f"{u.name}: runtime process could not be stopped; source unit is untouched and still running",
                        "preflight_failed", hint="check source process permissions, then retry the move")
                if survivors or (not u.in_place and row and not row.pane_dead):
                    raise errors.AirshipError("frozen", "source process tree could not be confirmed stopped",
                                              hint=f"airship move resume {move_id}")
                # The process stop and session quiescence are separate proofs. Persist
                # the former even if the latter refuses the snapshot.
                rec["source_stopped_at"] = util.now()
                if rt:
                    reason = rt.session_quiescent(ref)
                    if reason:
                        # The tree has stopped: rollback, never a pre-freeze cancellation.
                        records.transition(rec, "frozen")
                        _persist(rec)
                        raise errors.refused(f"{u.name}: {reason}", "preflight_failed",
                                             hint="stop any other process driving this session, then retry the move")
                rec["frozen_at"] = util.now()
                rec["decisions"] = decisions.park(u.name, move_id)
                records.transition(rec, "frozen")
                state.update(u.name, state="frozen")
                _persist(rec, "snapshot")
                break
            if any(c.level == "fail" for c in hard):
                raise errors.refused(hard[0].detail or hard[0].title, "preflight_failed")
            if util.monotonic() >= end:
                raise errors.not_ready(why or "hard waits have not cleared", "idle_timeout")
        util.sleep(2)
    with records.move_lock(move_id):
        rec = _require(move_id, "src")
        if rec["state"] != "frozen":
            return rec
        root = paths.move_file(move_id, "")
        if root.exists():
            shutil.rmtree(root)
        root.mkdir(mode=0o700, parents=True, exist_ok=True)
        spec = {**rec["spec"], "source_stopped_at": rec["source_stopped_at"], "move_opts": {
            **rec.get("opts", {}), "have": (rec.get("dest_check") or {}).get("have", rec.get("opts", {}).get("have", []))}}
        manifest = workspace.snapshot(ctx, spec, str(root))
        from ..runtimes.base import SessionRef
        session = {}
        if rec["spec"].get("runtime"):
            rt = _runtime(rec["spec"]["runtime"])
            ref = SessionRef.from_json(rec.get("session_ref") or {"id": rec["spec"].get("session_id")})
            session = rt.export_session(ref, str(root))
            strategy = rec.get("opts", {}).get("carry", "auto")
            if not ref.id:
                strategy = "fresh"
            elif strategy == "auto":
                strategy = rec.get("report", {}).get("plan", {}).get("session", {}).get("strategy") or rt.carry_strategy(ref, rec.get("report", {}).get("dest_facts", {}))[0]
            session["strategy"] = strategy
            session.setdefault("id", ref.id)
        exec_sessions = {}
        if rec["spec"].get("kind") == "runner":
            exec_rec = store.read_json(paths.unit_dir(rec["name"]) / "exec.json", {})
            for key, step in exec_rec.items():
                if not isinstance(step, dict) or step.get("finished") is not None or not step.get("session_id"):
                    continue
                adapter = _runtime(step.get("runtime") or rec["spec"]["runtime"])
                unit = Unit.from_json({**rec["spec"], "host": ctx.host_id, "dir": rec["spec"]["cwd"],
                                       "session_id": step["session_id"]})
                ref = adapter.session_ref(unit, None)
                why = adapter.session_quiescent(ref)
                if why:
                    raise errors.refused(why, "preflight_failed")
                key_dir = "exec-sessions/" + util.sha256_bytes(key.encode())[:24]
                blob = adapter.export_session(ref, str(root / key_dir))
                exec_sessions[key] = {"runtime": adapter.name, "bundle_dir": key_dir, "session": blob}
        # Regenerated launch settings and briefs are omitted from control carry.
        control = root / "unit"
        if paths.unit_dir(rec["name"]).is_dir():
            shutil.copytree(paths.unit_dir(rec["name"]), control, dirs_exist_ok=True,
                            ignore=shutil.ignore_patterns("settings.json", "brief.md", "launch.sh"))
        for did in rec.get("decisions", []):
            d = store.read_json(paths.decision_file(did), None)
            if d:
                store.write_json(root / "decisions" / f"{did}.json", d)
        manifest.update(id=move_id, move_id=move_id, source_stopped_at=rec["source_stopped_at"],
                        source_unit_dir=str(paths.unit_dir(rec["name"])),
                        spec=rec["spec"], unit=rec["name"], created=util.now(), session=session, exec_sessions=exec_sessions, source=ctx.host_id, state=rec.get("state_snapshot", {}),
                        **{"from": ctx.host_id, "to": rec["to"], "decisions": rec.get("decisions", [])})
        rec["manifest_sha256"] = records._write_manifest(root, manifest)
        rec["manifest"] = store.read_json(root / records.MANIFEST, manifest)
        rec["ws_digest_at_freeze"] = manifest.get("digest_at_freeze") or manifest.get("workspace", {}).get("digest_at_freeze")
        records.transition(rec, "snapshotted")
        _persist(rec, "transfer")
        return rec



class _Created(list):
    def __init__(self, items, rec):
        super().__init__(items)
        self.rec = rec

    def append(self, item):
        super().append(item)
        _persist(self.rec)

    def extend(self, items):
        for item in items:
            self.append(item)


def _rehydrate(ctx, rec, manifest):
    # Dependency dirs were omitted from the bundle; retain S's mirror-rule plan.
    jobs = manifest.get("deps", manifest.get("workspace", {}).get("deps"))
    root = rec.get("root") or rec["cwd"]
    if jobs is None:
        jobs = deps.plan(root, rec.get("opts", {}).get("framework_jobs", []),
                         rec.get("opts", {}).get("rehydrate_mode", "extend"))
    fw = ctx.fw if ctx.has("fw") or "fw" in getattr(ctx, "_loaders", {}) else None
    hook = fw.move.rehydrate if fw else {}
    if hook.get("exec") and deps._repo_jobs(root) is None and not any(j.get("requires_repo_trust") for j in jobs):
        from ..framework import exec as fw_exec
        try:
            result = fw_exec.call(fw, hook["exec"], "move.rehydrate", {"root": root, "unit": rec["spec"],
                "builtin": jobs, "$cwd": root, "$host": {"id": ctx.host_id}}, timeout=hook.get("timeout_s", 900))
            extra = result.get("jobs", [])
            if not isinstance(extra, list) or any(not isinstance(j, dict) or not isinstance(j.get("argv"), list) for j in extra):
                raise ValueError("framework returned invalid dependency jobs")
            jobs = extra if result.get("replace") else jobs + extra
            rec.setdefault("notes", []).extend(str(note) for note in result.get("notes", []))
        except Exception as exc:
            rec.setdefault("notes", []).append("framework dependency hook failed: " + util.one_line(exc))
    move_env = {"AIRSHIP_MOVE_ID": rec["id"], "AIRSHIP_MOVE_FROM": rec["source"],
                "AIRSHIP_MOVE_TO": rec["to"], "AIRSHIP_UNIT": rec["name"]}
    jobs = prompt._mapped(jobs, rec.get("path_map", {}))
    jobs = [{**job, "env": {**job.get("env", {}), **move_env}} for job in jobs]
    return deps.run(jobs, root, timeout=float(records._options(ctx).get("install_timeout_s", 900)))


def _resume_note(ctx, rec):
    fw = ctx.fw if ctx.has("fw") or "fw" in getattr(ctx, "_loaders", {}) else None
    if not fw or not fw.move.resume_note:
        return
    from ..framework.render import render
    try:
        text = Path(fw.move.resume_note).read_text(encoding="utf-8")
        rec.setdefault("report", {})["resume_note"] = render(text, {"unit": rec["spec"],
            "host": {"id": ctx.host_id}, "settings": fw.setting_values, "move": rec,
            "root": rec.get("root") or rec.get("cwd"), "from": rec["source"], "to": rec["to"]})
    except Exception as exc:
        rec.setdefault("notes", []).append("framework resume note unavailable: " + util.one_line(exc))

def _prepare(ctx, move_id):
    with records.move_lock(move_id):
        rec = _require(move_id, "dst")
        if rec["state"] in _TARGETS["prepare"]:
            return rec
        if rec["state"] != "staged":
            raise errors.refused("destination is not staged", "preflight_failed")
        root = paths.move_file(move_id, "")
        manifest, bad = records._verify_bundle(root, rec.get("manifest_sha256"))
        if bad:
            raise errors.refused("invalid staged bundle: " + "; ".join(bad), "preflight_failed")
        _persist(rec, "prepare")
        rec["created"] = _Created(rec.get("created", []), rec)
        landing = {**manifest, "unit": manifest.get("spec", {})} if isinstance(manifest.get("unit"), str) else manifest
        landed = workspace.land(ctx, landing, str(root), rec)
        rec.update(landed)
        rec["cwd"] = landed["cwd"]
        rec["created"] = landed.get("created", [])
        rec["path_map"] = landed.get("path_map", {})
        rec["manifest"] = manifest
        _persist(rec)
        bad = workspace.verify(manifest, rec["cwd"])
        if bad:
            raise errors.refused("workspace verification failed: " + "; ".join(bad), "preflight_failed")
        carries_workspace = manifest.get("workspace", {}).get("mode") != "none"
        rec["ws_digest_prepared"] = (landed.get("ws_digest_prepared") or _workspace_digest(landed.get("root", rec["cwd"]))) if carries_workspace else None
        session = manifest.get("session") or {}
        if rec["spec"].get("runtime"):
            rt = _runtime(rec["spec"]["runtime"])
            rec["created"].extend(rt.import_session(session, str(root), rec["cwd"]))
            _persist(rec)
            why = rt.verify_session_files(session, rec["cwd"]) if session.get("strategy", "resume") == "resume" or session.get("files") else ""
            if why:
                raise errors.refused(why, "preflight_failed")
            if session.get("id"):
                rec["carried_transcript"] = rt.transcript(session["id"], rec["cwd"])
        for carried in manifest.get("exec_sessions", {}).values():
            adapter = _runtime(carried["runtime"])
            session_root = root / carried["bundle_dir"]
            if not session_root.is_relative_to(root) or ".." in Path(carried["bundle_dir"]).parts:
                raise errors.refused("unsafe carried exec session", "preflight_failed")
            rec["created"].extend(adapter.import_session(carried["session"], str(session_root), rec["cwd"]))
            _persist(rec)
            why = adapter.verify_session_files(carried["session"], rec["cwd"])
            if why:
                raise errors.refused(why, "preflight_failed")
        control = root / "unit"
        dest_unit = paths.unit_dir(rec["name"])
        if manifest.get("source_unit_dir"):
            rec["path_map"][manifest["source_unit_dir"]] = str(dest_unit)
        if control.is_dir():
            if not dest_unit.exists():
                rec["created"].append({"kind": "dir", "path": str(dest_unit), "control": True})
                _persist(rec)
            shutil.copytree(control, dest_unit, dirs_exist_ok=True)
            exec_file = dest_unit / "exec.json"
            if exec_file.is_file():
                def clear_holds(doc):
                    doc.pop("held_at", None)
                    for step in doc.values():
                        if isinstance(step, dict):
                            step.pop("held_at", None)
                store.update_json(exec_file, clear_holds)
            for item in rec["created"]:
                if item.get("control"):
                    item["digest"] = _workspace_digest(item["path"])
            _persist(rec)
        decision_dir = paths.move_file(move_id, ".decisions")
        files = []
        for file in sorted((root / "decisions").glob("*.json")):
            doc = store.read_json(file, {})
            doc["host"] = ctx.host_id
            doc["moving_to"] = move_id
            if doc.get("asker", {}).get("kind") == "unit":
                doc["asker"]["unit"] = rec["name"]
            target = decision_dir / file.name
            store.write_json(target, doc)
            files.append(str(target))
        rec["decisions"] = [store.read_json(file)["id"] for file in files]
        _persist(rec)
        rec["decisions"] = decisions.install_parked(files)
        shutil.rmtree(decision_dir, ignore_errors=True)
        _persist(rec)
        try:
            rec["rehydrate"] = _rehydrate(ctx, rec, manifest)
        except Exception as exc:
            rec["rehydrate"] = [{"id": "dependencies", "cmd": "rehydrate", "ok": False,
                                 "last_line": util.one_line(exc)}]
        rec.setdefault("notes", []).extend(j.get("last_line", "dependency install failed")
                                          for j in rec["rehydrate"] if not j.get("ok"))
        bad = workspace.verify(manifest, rec["cwd"])
        if bad:
            raise errors.refused("workspace changed during dependency rebuild: " + "; ".join(bad), "preflight_failed",
                                 hint="fix the dependency rebuild so it preserves carried files, then retry the move")
        if carries_workspace:
            rec["ws_digest_prepared"] = _workspace_digest(rec.get("root") or rec["cwd"])
        records.transition(rec, "prepared")
        _persist(rec, "fence")
        return rec


def _start(ctx, rec, rollback=False):
    spec = prompt._mapped(dict(rec["spec"]), rec.get("path_map", {}))
    spec.update(name=rec["name"], host=ctx.host_id, cwd=rec.get("cwd") or spec.get("cwd"),
                permission=None, cwd_strategy="caller")
    opts = rec.get("opts", {})
    if rollback:
        spec["settings"] = {**spec.get("settings", {}), "move_rollback": rec["id"]}
    if not rollback:
        for key, source_key in (("model", "model_source"), ("ctx_limit", "ctx_limit_source")):
            if spec.get(source_key) and spec[source_key] != "explicit" and not (key == "model" and spec.get("provider")):
                spec[key] = None
                if key == "ctx_limit" and not spec[source_key].startswith("derived:"):
                    spec[source_key] = None
                if key == "model":
                    spec["context_snapshot"] = None
        for key in ("model", "effort", "ctx_limit"):
            if opts.get(key) is not None:
                spec[key] = opts[key]
                if key == "ctx_limit":
                    spec["ctx_limit_source"] = None
                elif key == "model":
                    spec["context_snapshot"] = None
        spec.setdefault("settings", {})
        spec["settings"] = {**spec["settings"], "env": {
            **spec["settings"].get("env", {}), "AIRSHIP_RESUME": "1"}, "move_id": rec["id"],
            "move_hold": True}
    sid = (rec.get("manifest", {}).get("session") or {}).get("id") or spec.get("session_id")
    strategy = (rec.get("manifest", {}).get("session") or {}).get("strategy", "resume")
    if rollback:
        sid, strategy = spec.get("session_id"), "resume"
    if strategy != "resume" or spec.get("kind") in ("runner", "command"):
        sid = None
    for job in (rec.get("manifest", {}).get("deps") or rec.get("manifest", {}).get("workspace", {}).get("deps") or []):
        envrc = Path(spec["cwd"]) / ".envrc"
        if (job.get("id") == "direnv-allow" and envrc.is_file() and shutil.which("direnv")
                and util.sha256_file(envrc) == job.get("envrc_sha256")):
            spec.setdefault("settings", {})["direnv"] = True
    spec["resume_id"] = sid
    # Core's start regenerates settings, launcher and brief under this host's policy.
    launch = spec if spec.get("kind") == "runner" else {**spec, "prompt": None, "prompt_file": None}
    u = units.start(ctx, UnitSpec.from_json(launch),
                    resume=sid, prompt=prompt.rollback_prompt(rec) if rollback else None)
    owned = None if rollback else next((item for item in rec.get("created", []) if item.get("kind") == "worktree"), None)
    metadata = {"owns_worktree": bool(spec.get("owns_worktree")) if rollback else bool(owned),
                "branch_created": spec.get("branch_created") if rollback else
                    next((item["name"] for item in rec.get("created", []) if item.get("kind") == "branch"), None),
                "branch": spec.get("branch") if rollback else rec.get("branch")}
    if state.get(rec["name"]):
        state.update(rec["name"], **metadata)
        store.update_json(paths.unit_dir(rec["name"]) / "spec.json", lambda saved: saved.update(metadata), default={})
    return u



def _revive_verified(ctx, rec):
    if rec.get("command_deferred"):
        return rec
    st = state.get(rec["name"]) or {}
    server = tmux.managed()
    row = server.pane(st.get("pane_id") or rec.get("pane"))
    if row and not row.pane_dead:
        return rec
    if st and (st.get("move") or {}).get("id") != rec["id"] and st.get("settings", {}).get("move_id") != rec["id"]:
        raise errors.AirshipError("release_pending", "destination name is held by another unit",
                                  hint=f"airship move show {rec['id']}")
    server.kill_session(rec["name"])
    state.delete(rec["name"])
    u = _start(ctx, rec)
    rec.update(pane=u.pane_id, target=u.target, session_id=u.session_id, resumed_at=util.now(), revived=True)
    state.lease(u.name, rec["id"], "dest", "verify")
    state.update(u.name, **{k: st[k] for k in ("outbox", "move_delivered", "move_resume_text") if k in st})
    _persist(rec)
    return rec


def _runner_held(rec):
    exec_rec = store.read_json(paths.unit_dir(rec["name"]) / "exec.json", {})
    held = [(state.get(rec["name"]) or {}).get("exec_held_at"), exec_rec.get("held_at")]
    held += [v.get("held_at") for v in exec_rec.values() if isinstance(v, dict)]
    return any(isinstance(t, (int, float)) and t >= rec["resumed_at"] for t in held)


def _commit(ctx, move_id):
    with records.move_lock(move_id):
        rec = _require(move_id, "dst")
        if rec.get("reconciled"):
            return rec
        if rec["state"] in _TARGETS["commit"]:
            return rec
        if rec["state"] not in ("prepared", "starting", "verified"):
            raise errors.refused("destination cannot commit", "preflight_failed")
        # Fence proof is passed by the driver; no host contacts another host directly.
        if not rec.get("fence") or rec["fence"].get("state") != "committing":
            raise errors.refused("source has not passed the fence", "preflight_failed")
        if rec["state"] == "prepared":
            if rec.get("ws_digest_prepared") and _workspace_digest(rec.get("root") or rec["cwd"]) != rec["ws_digest_prepared"]:
                raise errors.refused("destination workspace changed after preparation", "preflight_failed",
                                     hint="inspect the salvaged destination workspace, then retry the move")
            records.transition(rec, "starting")
            rec["resumed_at"] = util.now()
            if rec["spec"].get("runtime"):
                sid = rec.get("manifest", {}).get("session", {}).get("id")
                transcript = _runtime(rec["spec"]["runtime"]).transcript(sid, rec.get("cwd") or rec["spec"].get("cwd", "")) if sid else None
                rec["size0"] = Path(transcript).stat().st_size if transcript and Path(transcript).is_file() else 0
            _persist(rec, "start")
        if rec["state"] == "starting":
            st = state.get(rec["name"]) or {}
            command = rec["spec"].get("kind") == "command"
            if command:
                # Command units without exec have no process until go.
                rec["command_deferred"] = True
            else:
                u = units.find(rec["name"]) if ((st.get("move") or {}).get("id") == move_id or
                    st.get("settings", {}).get("move_id") == move_id) and st.get("pane_id") else _start(ctx, rec)
                rec.update(pane=u.pane_id, target=u.target, session_id=u.session_id)
                plan = rec.setdefault("report", {}).setdefault("plan", {})
                plan["model"] = {"value": u.model, "source": (state.get(u.name) or {}).get("model_source"),
                                 "changed": u.model != rec["spec"].get("model")}
                plan.setdefault("permissions", {})["dest"] = u.permission
                state.update(u.name, origin="moved")
                state.lease(rec["name"], move_id, "dest", "verify")
                carried = rec.get("manifest", {}).get("state", {})
                state.update(rec["name"], **{k: carried[k] for k in ("outbox", "auto", "parent") if k in carried})
            _persist(rec, "verify")
    end = util.monotonic() + float(records._options(ctx).get("verify_s", 90))
    why = "destination is not ready"
    while True:
        with records.move_lock(move_id):
            rec = _require(move_id, "dst")
            if rec["state"] not in ("starting", "verified"):
                return rec
            if rec["state"] == "verified":
                rec = _revive_verified(ctx, rec)
                if rec.get("revived") and not rec.get("command_deferred"):
                    u = units.find(rec["name"])
                    _, pv = _view(u)
                    if rec["spec"].get("kind") == "runner":
                        why = "" if pv and not pv.row.pane_dead and _runner_held(rec) else "runner has not reached the exec hold"
                    else:
                        rt = _runtime(u.runtime)
                        sess = rec.get("manifest", {}).get("session") or {}
                        sid = (sess.get("id") if sess.get("strategy", "resume") == "resume" else u.session_id) or u.session_id
                        why = rt.verify_resumed(pv, sid, rec["resumed_at"], rec.get("size0", 0)) if pv else "destination restarting"
                    if why:
                        if util.monotonic() >= end:
                            raise errors.AirshipError("release_pending", why, hint=f"airship move resume {move_id}")
                    else:
                        rec.pop("revived", None)
                        _persist(rec)
                        break
                else:
                    break
            if rec.get("command_deferred"):
                why = ""
            else:
                u = units.find(rec["name"])
                _, pv = _view(u)
                if not pv or pv.row.pane_dead:
                    why = "destination process exited before verify"
                elif rec["spec"].get("kind") == "runner":
                    why = "" if _runner_held(rec) else "runner has not reached the exec hold"
                else:
                    rt = _runtime(u.runtime)
                    blocked = rt.blocked(pv, state.get(u.name) or {})
                    if blocked and blocked.kind != "permission":
                        raise errors.refused(f"destination {blocked.kind}: {blocked.text}", "preflight_failed")
                    sess = rec.get("manifest", {}).get("session") or {}
                    sid = sess.get("id") if sess.get("strategy", "resume") == "resume" else u.session_id
                    why = rt.verify_resumed(pv, sid or u.session_id or "", rec["resumed_at"], rec.get("size0", 0))
                    if not why and not blocked:
                        # Verification owns this destination lease; external senders stay fenced.
                        ready_state = {**(state.get(u.name) or {}), "move": None, "move_id": None}
                        view = PaneView(row=copy.copy(pv.row), procs=pv.procs, capture=pv.capture)
                        view.row.tags = {k: v for k, v in pv.row.tags.items() if k != "move"}
                        obs = rt.observe(view, ready_state, {})
                        why = rt.ready_for_input(view, ready_state, obs)
                    if not why and blocked:
                        rec.setdefault("notes", []).append("destination is waiting for operator permission; resume prompt is queued")
            if not why and rec["state"] == "starting":
                records.transition(rec, "verified")
                rec["verified_at"] = util.now()
                _persist(rec, "go")
                break
            if util.monotonic() >= end:
                raise errors.refused(why, "preflight_failed", hint=f"fix destination then airship move resume {move_id}")
        util.sleep(2)
    with records.move_lock(move_id):
        rec = _require(move_id, "dst")
        if rec["state"] != "verified":
            return rec
        decisions.unpark(rec.get("decisions", []))
        # The keyed outbox is persisted with state before sending. Replaying go enqueues the
        # same key and flushes it; the delivered-key ledger prevents a second prompt.
        if not rec.get("go_delivered_at"):
            _resume_note(ctx, rec)
            text = prompt.resume_prompt(rec, rec.get("manifest", {}), rec.get("report", {}))
            strategy = rec.get("manifest", {}).get("session", {}).get("strategy")
            if strategy == "handoff":
                handoff = paths.unit_dir(rec["name"]) / "handoff.md"
                if handoff.is_file():
                    text += "\n\n" + handoff.read_text(encoding="utf-8", errors="replace")
                if rec.get("carried_transcript"):
                    text += "\n\nPrevious transcript: " + rec["carried_transcript"]
            if strategy == "fresh" and rec["spec"].get("prompt"):
                text = rec["spec"]["prompt"] + "\n\n" + text
            if rec.get("command_deferred"):
                st = state.get(rec["name"]) or {}
                # A command may already have run between launch and the go receipt.
                recovered = st.get("settings", {}).get("move_id") == move_id and st.get("pane_id")
                u = units.find(rec["name"]) if recovered else _start(ctx, rec)
                rec.update(pane=u.pane_id, target=u.target, session_id=u.session_id)
                state.update(u.name, origin="moved")
                state.lease(rec["name"], move_id, "dest", "go")
            else:
                _go_prompt(rec, text)
            rec["go_delivered_at"] = util.now()
            _persist(rec)
        records.transition(rec, "live")
        _persist(rec, "release")
        return rec


def _go_prompt(rec, text):
    from ..core import delivery
    name, key = rec["name"], f"move:{rec['id']}:go"
    st = state.get(name) or {}
    if key in st.get("move_delivered", []):
        return
    if any(isinstance(item, dict) and item.get("id") == key for item in st.get("outbox", [])):
        return
    if rec["spec"].get("kind") == "runner":
        state.update(name, move_resume_text=text)
        return
    u = units.find(name)
    server, pv = _view(u)
    if not pv or pv.row.pane_dead:
        raise errors.not_ready("destination exited before go", "not_running")
    rt = _runtime(u.runtime)
    blocked = rt.blocked(pv, st)
    if blocked and blocked.kind == "permission" and not rec.get("go_attempt_at"):
        def enqueue(st):
            outbox = st.setdefault("outbox", [])
            if not any(isinstance(item, dict) and item.get("id") == key for item in outbox):
                outbox.insert(0, {"id": key, "text": text, "created": util.now()})
        state.mutate(name, enqueue)
        return
    claimed = delivery._claim(name, rec["id"])
    try:
        attempt = rec.get("go_attempt_at")
        if attempt is not None:
            if not rt.submitted(server, u.pane_id, state.get(name) or {}, attempt):
                raise errors.AirshipError("release_pending", "resume prompt submission is unconfirmed",
                    hint=f"inspect {name} on {rec['to']}, then airship move resume {rec['id']}")
        else:
            ordinary = delivery.ready(u, pv)
            st = state.get(name) or {}
            lease = st.get("move") or {}
            owns_go = rec["state"] == "verified" and lease.get("id") == rec["id"] and lease.get("role") == "dest"
            if ordinary and not (ordinary == "moving" and owns_go):
                raise errors.not_ready(ordinary, "busy")
            # go owns the destination lease; retain the ordinary adapter input checks.
            adapter_state = {**st, "move": None, "move_id": None}
            adapter_view = PaneView(row=copy.copy(pv.row), procs=pv.procs, capture=pv.capture)
            adapter_view.row.tags = {k: v for k, v in pv.row.tags.items() if k != "move"}
            obs = rt.observe(adapter_view, adapter_state, {})
            why = rt.ready_for_input(adapter_view, adapter_state, obs)
            if why or rt.blocked(pv, state.get(name) or {}):
                raise errors.not_ready(why or "dialog open", "busy")
            rec["go_attempt_at"] = util.now_f()
            _persist(rec)
            rt.send(server, u.pane_id, text)
            if not rt.submitted(server, u.pane_id, state.get(name) or {}, rec["go_attempt_at"]):
                raise errors.AirshipError("release_pending", "resume prompt submission is unconfirmed",
                    hint=f"inspect {name} on {rec['to']}, then airship move resume {rec['id']}")
        def receipt(st):
            if key not in st.setdefault("move_delivered", []):
                st["move_delivered"].append(key)
        state.mutate(name, receipt)
    finally:
        delivery.revert(name, claimed)


def _abort(ctx, rec, expire=False):
    if rec["state"] in ("aborted", "expired") and rec.get("abort_complete"):
        return rec
    if rec["state"] in ("verified", "live", "committed"):
        raise errors.refused("verified destination can never abort", "past_freeze")
    if rec["state"] not in ("aborted", "expired"):
        records.transition(rec, "expired" if expire else "aborted")
        _persist(rec)
    st = state.get(rec["name"]) or {}
    owned = (st.get("move") or {}).get("id") == rec["id"] or st.get("settings", {}).get("move_id") == rec["id"]
    if not rec.get("pane") and owned:
        rec["pane"] = st.get("pane_id")
    if rec.get("pane"):
        server = tmux.managed()
        row = server.pane(rec["pane"])
        if row:
            pids = [p["pid"] for p in procs.proc_tree(row.pane_pid or 0, procs.proc_table())]
            if freeze.kill_and_confirm(pids):
                raise errors.AirshipError("frozen", "destination abort could not confirm process death",
                                          hint=f"airship move resume {rec['id']}")
            server.kill_pane(rec["pane"])
        rec.pop("pane", None)
        _persist(rec)
    controls = [item for item in rec.get("created", []) if item.get("control")]
    cleanup_rec = {**rec, "created": [item for item in rec.get("created", []) if not item.get("control")]}
    cleaned = workspace.abort(ctx, cleanup_rec)
    if cleaned:
        rec.update(cleaned)
    for item in controls:
        result = workspace.abort(ctx, {**rec, "created": [item], "ws_digest_prepared": item.get("digest")})
        rec.setdefault("salvage", []).extend(result.get("salvage", []))
    with store.locked(paths.decisions_dir() / ".lock"):
        for did in rec.get("decisions", []):
            p = paths.decision_file(did)
            d = store.read_json(p, {})
            if d.get("status") == "moving" and d.get("moving_to") == rec["id"]:
                p.unlink(missing_ok=True)
    st = state.get(rec["name"]) or {}
    if owned:
        state.delete(rec["name"])
    _drop_reservation(ctx, rec)
    shutil.rmtree(paths.move_file(rec["id"], ""), ignore_errors=True)
    shutil.rmtree(paths.move_file(rec["id"], ".partial"), ignore_errors=True)
    shutil.rmtree(paths.move_file(rec["id"], ".decisions"), ignore_errors=True)
    rec["abort_complete"] = True
    _persist(rec)
    return rec


def _drop_reservation(ctx, rec):
    reservation = rec.get("reservation") or {}
    rid = reservation.get("id") or reservation.get("reservation_id") or rec["id"]
    placement.release_reservation(ctx, ctx.host_id, rid)


def _detach_adopted(ctx, rec, st):
    u = Unit.from_json({**rec.get("state_snapshot", {}), **st, "name": rec["name"], "host": ctx.host_id})
    server, pv = _view(u)
    if pv and pv.row.pane_pid == u.pane_pid:
        tmux.AdoptedPane(server, u.pane_id).set_tags({"unit": None, "origin": None, "host": None})


def _rollback(ctx, rec, args):
    # Keep tick/restart out of the gap between clearing the frozen lease and relaunching.
    with store.locked(paths.state_dir() / "placement.lock"), \
            store.locked(store.lock_path(paths.unit_state(rec["name"]))):
        return _rollback_source(ctx, rec, args)


def _rollback_source(ctx, rec, args):
    if rec["state"] == "rolled_back":
        return rec
    for key in ("failed_phase", "error", "hint"):
        if args.get(key) is not None:
            rec[key] = args[key]
    if rec["state"] in ("leased", "quiescing") and not rec.get("freeze_intent_at"):
        return _cancel(rec)
    if rec["state"] in ("released", "cancelled"):
        raise errors.refused("source cannot roll back", "past_freeze")
    if args.get("dest_down"):
        if args["dest_down"] != rec["to"]:
            raise errors.usage("--dest-down must name the recorded destination")
        rec["forced_dest_down"] = args["dest_down"]
    if args.get("dest_abort_confirmed"):
        rec["dest_abort_confirmed"] = True
    if rec["state"] == "quiescing":
        records.transition(rec, "frozen")
    if rec["state"] != "rolling_back":
        records.transition(rec, "rolling_back")
        _persist(rec)
    st = state.get(rec["name"]) or {}
    recovered = st.get("settings", {}).get("move_rollback") == rec["id"] and st.get("pane_id")
    if recovered:
        rec["rollback_started"] = True
        rec["rollback_pane"] = st["pane_id"]
    if not rec.get("rollback_started"):
        table = procs.proc_table()
        own = freeze.classify(table, {**rec["spec"], **st})
        pids = own.get("agent", []) + own.get("children", [])
        if rec["spec"].get("owns_worktree"):
            pids += own.get("strays", [])
        if freeze.kill_and_confirm(pids):
            raise errors.AirshipError("frozen", "source agent could not be stopped for rollback",
                                      hint=f"airship move resume {rec['id']}")
        # Clear lease only under the move lock, so core start can recreate the dead pane.
        state.release_lease(rec["name"])
        if st.get("in_place"):
            _detach_adopted(ctx, rec, st)
        if st.get("pane_id") and not st.get("in_place"):
            tmux.managed().kill_session(rec["name"])
        state.delete(rec["name"])
        u = _start(ctx, rec, rollback=True)
        carried = rec.get("state_snapshot", {})
        state.update(rec["name"], **{k: carried[k] for k in ("outbox", "auto", "parent") if k in carried})
        rec["rollback_started"] = True
        rec["rollback_pane"] = u.pane_id
        _persist(rec)
    decisions.unpark(rec.get("decisions", []))
    state.release_lease(rec["name"])
    state.update(rec["name"], move_failed=rec["id"], move_failed_at=util.now())
    if rec.get("rollback_pane"):
        tmux.managed().set_tags(rec["rollback_pane"], {"move_failed": rec["id"]})
    records.transition(rec, "rolled_back")
    rec["rolled_back_at"] = util.now()
    _persist(rec)
    return rec


def _cancel(rec):
    if rec["state"] == "cancelled":
        return rec
    if rec.get("freeze_intent_at"):
        raise errors.refused("freeze has started; use rollback", "past_freeze")
    records.transition(rec, "cancelled")
    state.release_lease(rec["name"])
    if (rec.get("error") or rec.get("terminal_error")) and state.get(rec["name"]):
        state.update(rec["name"], move_failed=rec["id"], move_failed_at=util.now())
    _persist(rec)
    return rec


def _release(ctx, rec, args):
    if rec["state"] == "released":
        return rec
    proof = args.get("dest") or {}
    if proof.get("state") not in ("verified", "live", "committed") or proof.get("id") != rec["id"]:
        raise errors.refused("release needs destination verification", "preflight_failed")
    if rec["state"] != "committing":
        raise errors.refused("source has not passed the fence", "past_freeze")
    manifest = rec.get("manifest") or {}
    rec["verified_dest"] = proof
    _persist(rec)
    if not rec.get("archived"):
        previous = next((h for h in history.records(name=rec["name"]) if h.move_id == rec["id"]), None)
        u = units.find(rec["name"])
        hr = previous or history.archive(u, reason=f"moved → {rec['to']}", moved_to=rec["to"], move_id=rec["id"])
        rec["archived"] = hr.id
        _persist(rec)
    st = state.get(rec["name"]) or {}
    if st.get("in_place"):
        _detach_adopted(ctx, rec, st)
    else:
        tmux.managed().kill_session(rec["name"])
    ws = manifest.get("workspace", {})
    if ws.get("mode") == "git-owned" and not rec.get("backup_ref"):
        from ..repo.git import _main_checkout
        rec["backup_ref"] = {"repo": _main_checkout(ws["root"]), "head": ws["head"]}
        _persist(rec)
    cleaned = workspace.release(ctx, rec)
    if cleaned:
        rec.update(cleaned)
    with store.locked(paths.decisions_dir() / ".lock"):
        for did in rec.get("decisions", []):
            paths.decision_file(did).unlink(missing_ok=True)
    bundle = paths.move_file(rec["id"], "")
    retained = paths.moves_dir() / "retained" / rec["id"]
    if bundle.exists():
        retained.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        if not retained.exists():
            os.replace(bundle, retained)
            store._fsync_dir(retained.parent)
    state.delete(rec["name"])
    records.transition(rec, "released")
    rec["released_at"] = util.now()
    _persist(rec, "finalize")
    return rec


def _finalize(ctx, rec):
    if rec["state"] == "committed":
        return rec
    if rec["state"] == "verified":
        rec = _commit(ctx, rec["id"])
    if rec["state"] != "live":
        raise errors.refused("destination is not live", "preflight_failed")
    state.release_lease(rec["name"])
    state.update(rec["name"], moved_from=rec["source"], moved_at=util.now(), move_notes=rec.get("notes", []))
    if rec.get("pane"):
        tmux.managed().set_tags(rec["pane"], {"move": None, "moved_from": rec["source"]})
    from ..core import delivery
    delivery.flush_outbox(rec["name"])
    _drop_reservation(ctx, rec)
    from ..repo.git import git
    for item in rec.get("created", []):
        if item.get("kind") == "ref" and item.get("name") == "refs/airship/moves/" + rec["id"]:
            result = git(item["repo"], "update-ref", "-d", item["name"], item["head"])
            if not result.ok:
                rec.setdefault("notes", []).append("import ref kept: it changed after preparation")
    shutil.rmtree(paths.move_file(rec["id"], ""), ignore_errors=True)
    records.transition(rec, "committed")
    rec["committed_at"] = util.now()
    _persist(rec)
    return rec



def _reconcile(ctx, move_id, args):
    decision, source = args.get("decision", {}), args.get("source_record", {})
    if decision.get("asker") != {"kind": "core", "label": "moves"} or decision.get("context") != move_id \
            or decision.get("status") != "answered" or decision.get("answered_by", {}).get("kind") != "operator":
        raise errors.refused("reconciliation needs an operator's recorded answer", "operator_only")
    if source.get("state") != "rolled_back" or source.get("forced_dest_down") != source.get("to"):
        raise errors.refused("reconciliation needs a forced rollback record", "preflight_failed")
    keep = args.get("keep")
    if keep not in (source.get("source"), source.get("to")) or decision.get("answer") != f"Keep {keep}":
        raise errors.refused("reconciliation answer does not name a copy", "preflight_failed")
    rec = records.load(move_id, "src") or records.load(move_id, "dst")
    if not rec:
        raise errors.not_found("reconciliation move not found", "move_not_found")
    if rec.get("reconciled"):
        return rec
    if ctx.host_id == keep:
        if rec["side"] == "dst":
            if rec["state"] == "verified":
                rec = _commit(ctx, move_id)
            rec = _finalize(ctx, rec)
        rec["reconciled"] = {"keep": keep, "decision": decision["id"], "at": util.now()}
        _persist(rec)
        return rec
    if not rec.get("salvage_snapshot"):
        u = units.find(rec["name"])
        server, pv = _view(u)
        table = pv.procs if pv else procs.proc_table()
        classified = freeze.classify(table, {**rec["spec"], **(state.get(u.name) or {})})
        if classified.get("hard_wait"):
            raise errors.not_ready("losing copy has a hard wait; reconciliation will retry", "blocked_wait")
        state.lease(u.name, move_id, "source" if rec["side"] == "src" else "dest", "freeze")
        pids = classified.get("agent", []) + classified.get("children", [])
        if rec["spec"].get("owns_worktree"):
            pids += classified.get("strays", [])
        if freeze.kill_and_confirm(pids):
            raise errors.AirshipError("frozen", "losing copy could not be confirmed stopped",
                                      hint=f"airship move show {move_id}")
        root = paths.move_file(move_id, ".salvage")
        root.mkdir(mode=0o700, parents=True, exist_ok=True)
        spec = {**rec["spec"], "cwd": u.dir, "source_stopped_at": util.now()}
        manifest = workspace.snapshot(ctx, spec, str(root))
        if u.runtime:
            rt = _runtime(u.runtime)
            ref = rt.session_ref(u, pv)
            why = rt.session_quiescent(ref)
            if why:
                raise errors.AirshipError("frozen", why, hint=f"airship move show {move_id}")
            manifest["session"] = rt.export_session(ref, str(root))
        records._write_manifest(root, {**manifest, "move_id": move_id, "id": move_id, "unit": rec["name"], "spec": spec})
        rec["salvage_snapshot"] = str(root)
        _persist(rec)
    st = state.get(rec["name"])
    if st:
        u = units.find(rec["name"])
        previous = next((h for h in history.records(name=u.name) if h.move_id == move_id and "reconciliation" in h.last_line), None)
        if not previous:
            history.archive(u, reason=f"move reconciliation: kept {keep}; salvage {rec['salvage_snapshot']}", move_id=move_id)
        if u.in_place:
            _detach_adopted(ctx, rec, st)
            state.delete(u.name)
        else:
            tmux.managed().kill_session(u.name)
            state.delete(u.name)
    rec["reconciled"] = {"keep": keep, "decision": decision["id"], "at": util.now(), "stopped": True}
    _persist(rec)
    return rec

def _job(ctx, op, move_id):
    side = _JOBS[op]
    with records._job_lock(move_id, op) as acquired:
        if not acquired:
            return _require(move_id, side)
        try:
            rec = {"export": _export, "prepare": _prepare, "commit": _commit}[op](ctx, move_id)
        except Exception as exc:
            err = exc if isinstance(exc, errors.AirshipError) else errors.internal(util.one_line(exc))
            with records.move_lock(move_id):
                rec = _require(move_id, side)
                rec.update(error=err.to_json(), failed_phase=rec.get("last_step"), job_status="failed")
                _persist(rec)
                # Commit has autonomy after the driver disappears; verified can never abort.
                if op == "commit" and rec["state"] in ("prepared", "starting"):
                    try:
                        rec = _abort(ctx, rec)
                    except Exception as cleanup:
                        rec["abort_error"] = util.one_line(cleanup)
                        _persist(rec)
            raise err
        with records.move_lock(move_id):
            rec = _require(move_id, side)
            rec["job_status"] = "done"
            _persist(rec)
        return rec


def run_op(ctx, op: str, move_id: str, args: dict) -> dict:
    """Run one host op idempotently."""
    if op not in OPS:
        raise errors.usage(f"unknown move op {op!r}")
    args = dict(args or {})
    if ctx.dry_run and op not in ("check-source", "check-dest", "show", "units"):
        return {"move_id": move_id, "op": op, "args": args, "dry_run": True}
    if op == "show" and args.get("drive"):
        from . import driver
        return driver.drive(ctx, move_id)
    if op == "check-source":
        sf = facts.source_facts(ctx, args.get("unit", move_id), args.get("opts", {}))
        return {"facts": sf, "checks": [c.to_json() for c in checks.run_source(sf, args.get("opts", {}))]}
    if op == "check-dest":
        opts = args.get("opts", {})
        df = facts.dest_facts(ctx, args.get("spec", {}), opts)
        return {"facts": df, "checks": [c.to_json() for c in checks.run_dest(df, args.get("opts", {}))]}
    if op == "units":
        from ..core.activity import Poll
        poll = Poll.take()
        rows = {(r.socket, r.pane_id): r for r in poll.rows()}
        out = []
        for u in units.list_units(poll=poll):
            row = rows.get((u.socket, u.pane_id))
            spec = store.read_json(paths.unit_dir(u.name) / "spec.json", {})
            if not row or row.pane_dead or state.leased(u.name) or spec.get("on_move") == "refuse":
                continue
            out.append({**u.to_json(), "alive": True, "on_move": spec.get("on_move"),
                        "containers": freeze.containers({**u.to_json(), **spec})})
        return {"units": out}
    if op == "gc":
        from . import api
        return {"actions": api.on_tick(ctx)}
    if op == "send":
        return {"bytes": stream.send(ctx, move_id, ctx.stdout)}
    if op == "recv":
        with records.move_lock(move_id):
            rec = _require(move_id, "dst")
            if args.get("manifest_sha256"):
                if rec.get("manifest_sha256") and rec["manifest_sha256"] != args["manifest_sha256"]:
                    raise errors.refused("source manifest checksum changed", "preflight_failed")
                rec["manifest_sha256"] = args["manifest_sha256"]
            records._renew(rec)
            _persist(rec)
        return stream.recv(ctx, move_id, ctx.stdin)
    if op in _JOBS and args.get("job"):
        return _job(ctx, op, move_id)
    with records.move_lock(move_id):
        if op == "finalize" and args.get("reconcile"):
            return _reconcile(ctx, move_id, args["reconcile"])
        if op == "show":
            src, dst = records.load(move_id, "src"), records.load(move_id, "dst")
            if not src and not dst:
                raise errors.not_found(f"no move {move_id}", "move_not_found")
            for rec in (src, dst):
                if rec and args.get("driver") and rec["state"] not in (*records.SRC_TERMINAL, *records.DST_TERMINAL):
                    records._renew(rec, args["driver"] if rec["side"] == "src" else None)
                    if rec["side"] == "dst" and rec["state"] in ("reserved", "staged", "prepared"):
                        with store.locked(paths.state_dir() / "placement.lock"):
                            def renew(rows):
                                for row in rows:
                                    if row.get("move_id") == move_id:
                                        row["expires"] = rec["expires_at"]
                            store.update_json(paths.state_dir() / "reservations.json", renew, default=[])
                    _persist(rec)
            return {"src": src, "dst": dst, "events": records._events(move_id),
                    "jobs": {o: records._job_running(move_id, o) for o in _JOBS}}
        if op == "reserve":
            return _reserve(ctx, move_id, args)
        if op in _JOBS:
            rec = _lease_source(ctx, move_id, args) if op == "export" else _require(move_id, "dst")
            if op == "export" and args.get("dest_check"):
                rec["dest_check"] = args["dest_check"]
                _persist(rec)
            if rec["state"] in _TARGETS[op]:
                return rec
            if rec["state"] in (*records.SRC_TERMINAL, *records.DST_TERMINAL):
                raise errors.refused("move record is terminal", "past_freeze")
            if args.get("fence"):
                fence = args["fence"]
                if fence.get("id") != move_id or fence.get("state") != "committing":
                    raise errors.refused("invalid source fence proof", "preflight_failed")
                rec["fence"] = fence
            if op == "export" and rec.get("job_status") == "failed" and rec["state"] in ("leased", "quiescing"):
                # The driver decides on a failed wait; respawning here would clear the error before it sees it.
                return rec
            if not records._job_running(move_id, op):
                rec["job_status"] = "running"
                rec.pop("error", None)
                _persist(rec)
                argv = paths.self_argv() + ["_move", op, move_id, json.dumps({"job": True})]
                try:
                    rec["job_pid"] = util.spawn_detached(argv, paths.move_file(move_id, f".{op}.log"))
                except Exception as exc:
                    rec.update(job_status="failed", failed_phase=rec.get("last_step"),
                               error=errors.internal("move job could not start: " + util.one_line(exc)).to_json())
                _persist(rec)
            return rec
        side = "src" if op in ("fence", "release", "rollback", "cancel") else "dst"
        if op == "cancel" and not records.load(move_id, "src") and args.get("unit") and args.get("to"):
            rec = records._new(move_id, "src", "leased", name=args["unit"], unit=args["unit"],
                               source=ctx.host_id, to=args["to"], spec=args.get("spec", {}))
            _persist(rec)
        rec = _require(move_id, side)
        if args.get("driver"):
            records._renew(rec, args["driver"] if side == "src" else None)
        if op == "fence":
            if rec["state"] == "committing" or rec["state"] == "released":
                return rec
            records.transition(rec, "committing")
            _persist(rec, "start")
            return rec
        if op == "release":
            return _release(ctx, rec, args)
        if op == "finalize":
            return _finalize(ctx, rec)
        if op == "abort":
            return _abort(ctx, rec, expire=bool(args.get("expire")))
        if op == "rollback":
            return _rollback(ctx, rec, args)
        if op == "cancel":
            if args.get("terminal_error"):
                rec["terminal_error"] = args["terminal_error"]
            return _cancel(rec)
    raise errors.internal(f"unhandled move op {op}")


def exec_hold(unit: str) -> int:
    """Block `airship exec` while the unit's destination record is starting/verified (0 = continue, 75 = aborted)."""
    move = state.leased(unit)
    move_id = move["move_id"] if move and move.get("role") == "dest" else None
    st = state.get(unit) or {}
    if not move_id and st.get("settings", {}).get("move_id"):
        candidate = st["settings"]["move_id"]
        rec = records.load(candidate, "dst") or {}
        if rec.get("name") == unit:
            move_id = candidate
    if not move_id:
        # The destination record precedes new-session; a runner may reach exec before
        # the launch call returns and before its pane lease can be mirrored.
        for mid in records._ids("dst"):
            rec = records.load(mid, "dst") or {}
            if rec.get("name") == unit and rec.get("state") in ("starting", "verified", "aborted") and not st:
                move_id = mid
                break
    if not move_id:
        return 0
    with records.move_lock(move_id):
        rec = records.load(move_id, "dst")
        if not rec or rec["state"] in ("live", "committed"):
            return 0
        state.update(unit, exec_held_at=util.now())
    while True:
        rec = records.load(move_id, "dst")
        if not rec or rec["state"] in ("aborted", "expired"):
            return 75
        if rec["state"] in ("live", "committed"):
            return 0
        util.sleep(0.2)


def cmd__move(ctx: Ctx, a: argparse.Namespace) -> dict:
    """Handler for `_move`."""
    rest = getattr(a, "rest", []) or []
    try:
        args = json.loads(ctx.stdin.read() if rest == ["-"] else rest[0]) if rest else {}
    except (ValueError, TypeError) as exc:
        raise errors.usage("move op arguments must be a JSON object") from exc
    if not isinstance(args, dict) or len(rest) > 1:
        raise errors.usage("move op arguments must be one JSON object")
    return run_op(ctx, a.op, getattr(a, "id", None), args)
