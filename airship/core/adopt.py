"""Adopt a known runtime session without touching the pane's enclosing shell."""

from __future__ import annotations


import re
import shlex
import shutil
import time
from pathlib import Path
from typing import TYPE_CHECKING

from .. import errors, paths, store, util, runtimes
from ..host import tmux, procs, platform
from ..model import Unit, UnitSpec, Caps, ROLE_PRESETS
from . import state, units, history, delivery, models
from .activity import Poll, _runtime, _observe

if TYPE_CHECKING:
    import argparse
    from ..context import Ctx


def _source(ctx, pane_ref):
    poll = Poll.take()
    row = units._pane_ref(pane_ref, poll)
    if row.pane_dead:
        raise errors.refused("pane is dead", "not_adoptable")
    pv = poll.view(row)
    runtime, process = _runtime(pv)
    if not runtime:
        raise errors.refused("no supported runtime process", "not_adoptable")
    adapter = runtimes.get(runtime)
    obs = _observe(adapter, pv, {})
    if not obs.session_id:
        raise errors.refused("no known session id", "not_adoptable", hint="send it a first prompt, then retry")
    argv = process.get("argv") or process.get("args") or []
    observed = adapter.parse_observed(shlex.split(argv) if isinstance(argv, str) else argv)
    return poll, row, pv, adapter, process, obs, observed


def _warn_source(ctx, srv, row, process, table):
    hint = ("Stop or disable the other supervisor's restart for this session, wait until idle, "
            "then reparent and verify that only one live copy of the conversation remains.")
    if srv.display(row.pane_id, "#{remain-on-exit}") in ("on", "1"):
        ctx.warn("adoption_remain_on_exit", "Source window has remain-on-exit on; another supervisor may restart the session.", hint)
    by_pid = {p["pid"]: p for p in table}
    parent = process["pid"]
    seen = set()
    while parent in by_pid and parent not in seen:
        seen.add(parent)
        shell = by_pid[parent]
        argv = shell.get("argv") or shell.get("args") or []
        if isinstance(argv, str):
            argv = argv.split()
        if argv and Path(argv[0]).name.lstrip("-") in platform.SHELLS:
            command = " ".join(argv[1:])
            if re.search(r"\b(?:while|until|for|echo|printf)\b", command):
                ctx.warn("adoption_wrapper", "Source runtime has a wrapper shell that may print an exit line or restart the session.", hint)
                break
        if parent == row.pane_pid:
            break
        parent = shell.get("ppid")


def adopt(ctx, pane_ref: str, *, name: str | None = None, role: str = "agent", mode: str | None = None, wait: float | None = None, force: bool = False) -> Unit:
    if role not in ("agent", "orchestrator"):
        raise errors.usage("invalid adoption role", "invalid_value")
    mode = mode or ("reparent" if ROLE_PRESETS[role].refresh else "in_place")
    mode = mode.replace("-", "_")
    if mode not in ("in_place", "reparent") or (wait is not None and not 0 <= wait <= 14400):
        raise errors.usage("invalid adoption mode or wait", "invalid_value")
    if mode == "in_place" and ROLE_PRESETS[role].refresh:
        raise errors.usage("role requires reparenting", "role_requires_reparent")
    poll, row, pv, adapter, process, obs, observed = _source(ctx, pane_ref)
    name = name or row.unit or re.sub(r"[^A-Za-z0-9_-]", "-", row.session)[:40].strip("-_") or "adopted"
    units._validate_name(name)
    if mode == "reparent" and ctx.dry_run:
        srv = tmux.Server(path=row.socket) if row.server == "airship" else tmux.ForeignServer(row.server, row.socket)
        _warn_source(ctx, srv, row, process, poll.procs)
    if ctx.dry_run:
        return Unit(name=name, host=ctx.host_id, role=role, caps=Caps() if mode == "in_place" else ROLE_PRESETS[role],
                    runtime=adapter.name, session_id=obs.session_id, dir=row.cwd, origin="adopted",
                    in_place=mode == "in_place", server=row.server if mode == "in_place" else "airship",
                    socket=row.socket if mode == "in_place" else tmux.managed(ctx.cfg).socket_path,
                    pane_id=row.pane_id if mode == "in_place" else None,
                    pane_pid=row.pane_pid if mode == "in_place" else None,
                    target=row.target if mode == "in_place" else name + ":0")
    expected_pid, sid, source_socket = row.pane_pid, obs.session_id, row.socket
    end = time.monotonic() + (wait or 0)
    while mode == "reparent" and not force:
        transient = Unit(name=name, host=ctx.host_id, runtime=adapter.name, session_id=sid,
                         server=row.server, socket=row.socket, pane_id=row.pane_id, pane_pid=row.pane_pid,
                         dir=row.cwd, in_place=True)
        why = delivery.ready(transient, pv)
        if not why:
            break
        if time.monotonic() >= end:
            code = why.replace(" ", "_")
            code = code if code in errors.CODES["not_ready"] else "busy"
            raise errors.not_ready(f"pane is {why}", code)
        ctx.emit({"type": "waiting", "pane": pane_ref, "reason": why})
        util.sleep(min(10, max(0, end - time.monotonic())))
        poll, row, pv, adapter, process, obs, observed = _source(ctx, pane_ref)
        if (row.socket, row.pane_pid, obs.session_id) != (source_socket, expected_pid, sid):
            raise errors.refused("source pane changed while waiting", "not_adoptable")
    with store.locked(paths.state_dir() / "placement.lock"), store.locked(store.lock_path(paths.unit_state(name))):
        existing = state.get(name)
        owned_source = existing and existing.get("in_place") and existing.get("socket") == row.socket and existing.get("pane_id") == row.pane_id
        if row.unit and not (owned_source and mode == "reparent"):
            raise errors.refused("pane already belongs to a unit", "already_exists")
        if existing and not (owned_source and mode == "reparent"):
            raise errors.refused(f"{name} already exists", "already_exists")
        if owned_source:
            units.refuse_if_moving(Unit.from_json(existing))
        srv = tmux.Server(path=row.socket) if row.server == "airship" else tmux.ForeignServer(row.server, row.socket)
        current = srv.pane(row.pane_id)
        if not current or current.pane_pid != expected_pid:
            raise errors.refused("source pane changed", "not_adoptable")
        fresh = _source(ctx, pane_ref)
        _, fresh_row, fresh_view, fresh_adapter, fresh_process, fresh_obs, observed = fresh
        if (fresh_row.socket, fresh_row.pane_pid, fresh_process["pid"], fresh_obs.session_id) != (source_socket, expected_pid, process["pid"], sid):
            raise errors.refused("source runtime changed", "not_adoptable")
        if mode == "reparent" and not force:
            transient = Unit(name=name, host=ctx.host_id, runtime=fresh_adapter.name, in_place=True,
                             pane_pid=expected_pid, session_id=sid)
            why = delivery.ready(transient, fresh_view)
            if why:
                raise errors.not_ready(f"pane is {why}", delivery._REASONS.get(why, "busy"))
        poll = fresh[0]
        if mode == "reparent":
            _warn_source(ctx, srv, fresh_row, fresh_process, poll.procs)
        recorded = existing if owned_source else {"session_id": sid, "model": observed.get("model")}
        # Missing argv settings are runtime-owned, including on future launches.
        settings = {"preserve_runtime_defaults": [key for key in ("model", "effort") if observed.get(key) is None]}
        resolved = models.resolve(ctx, role, adapter.name, {**observed, "state": {**recorded, **observed}, "settings": settings})
        u = Unit(name=name, host=ctx.host_id, role=role, caps=Caps() if mode == "in_place" else ROLE_PRESETS[role],
                 runtime=adapter.name, origin="adopted", server=row.server, socket=row.socket, target=row.target,
                 pane_id=row.pane_id, pane_pid=row.pane_pid, session_id=sid, dir=row.cwd,
                 model=resolved["model"], effort=resolved["effort"], ctx_limit=resolved["ctx_limit"],
                 permission=observed.get("permission") or "ask", in_place=True, started=util.now())
        spec = UnitSpec(name=name, role=role, runtime=adapter.name, cwd=row.cwd, model=u.model,
                        effort=u.effort, ctx_limit=u.ctx_limit, ctx_limit_source=resolved["ctx_limit_source"],
                        context_snapshot=recorded.get("context_snapshot"), settings=settings)
        if mode == "in_place":
            paths.unit_dir(name).mkdir(parents=True, exist_ok=True, mode=0o700)
            state.update(name, **{k: v for k, v in u.to_json().items() if k != "name"}, permission_source="observed",
                         transcript=fresh_obs.transcript,
                         ctx_limit_source=resolved["ctx_limit_source"], ctx_window=resolved["ctx_window"],
                         window_source=resolved["window_source"])
            store.write_json(paths.unit_dir(name) / "spec.json", spec.to_json())
            try:
                tmux.AdoptedPane(srv, row.pane_id).set_tags({"unit": name, "origin": "adopted", "host": ctx.host_id})
            except BaseException:
                state.delete(name)
                raise
            return u
        from . import placement
        cap = placement.capacity(ctx, ctx.host_id)
        why = placement.fits(cap, role, None)
        if why and not owned_source:
            raise placement._capacity_error(ctx, ctx.host_id, role, cap, why)
        def handoff():
            # Rendering may take time; recheck identity and readiness before the kill.
            latest = _source(ctx, pane_ref)
            _, latest_row, latest_view, _, latest_process, latest_obs, _ = latest
            if (latest_row.socket, latest_row.pane_pid, latest_process["pid"], latest_obs.session_id) != (source_socket, expected_pid, process["pid"], sid):
                raise errors.refused("source runtime changed", "not_adoptable")
            if not force:
                why = delivery.ready(u, latest_view)
                if why:
                    raise errors.not_ready(f"pane is {why}", delivery._REASONS.get(why, "busy"))
            if not owned_source:
                store.write_json(paths.unit_dir(name) / "spec.json", spec.to_json())
            history.archive(u, reason="reparented", adopted_as=name)
            pids = [p["pid"] for p in procs.proc_tree(latest_process["pid"], latest[0].procs)]
            remaining = procs.kill_pids(list(reversed(pids)))
            if remaining:
                raise errors.not_ready("source runtime did not exit", "busy", details={"pids": remaining})
            if owned_source:
                tmux.AdoptedPane(srv, row.pane_id).set_tags({"unit": None, "origin": None, "host": None})
                state.delete(name)

        spec.host = ctx.host_id
        # Use the actual launch builder once, handing off only its fully prepared plan.
        try:
            new = units._launch(ctx, spec, sid, None, source_handoff=handoff)
        except errors.AirshipError as exc:
            if exc.kind == "framework" and not exc.hint:
                exc.hint = "Fix the framework template, run airship framework validate, then retry reparenting."
            raise
        state.update(name, origin="adopted")
        tmux.managed(ctx.cfg).set_tags(new.pane_id, {"origin": "adopted"})
        new.origin = "adopted"
        return new


def release(ctx, name: str) -> dict:
    if ctx.dry_run:
        u = units._lookup(ctx, name)
        units.refuse_if_moving(u)
        if not u.in_place:
            raise errors.refused("only in-place units can be released", "not_adoptable")
        return {"released": u.id, "pane": u.pane_id}
    with store.locked(store.lock_path(paths.unit_state(name))):
        u = units.find(name)
        units.refuse_if_moving(u)
        if not u.in_place:
            raise errors.refused("only in-place units can be released", "not_adoptable")
        srv = tmux.Server(path=u.socket) if u.server == "airship" else tmux.ForeignServer(u.server, u.socket)
        row = srv.pane(u.pane_id)
        if row and row.pane_pid == u.pane_pid:
            tmux.AdoptedPane(srv, u.pane_id).set_tags({"unit": None, "origin": None, "host": None})
        state.delete(name)
        shutil.rmtree(paths.unit_dir(name), ignore_errors=True)
        return {"released": u.id, "pane": u.pane_id}


def cmd_adopt(ctx: Ctx, a: argparse.Namespace) -> dict:
    from .status import unit_json
    source = a.pane.rsplit(":", 1)
    mode = "reparent" if a.reparent else "in_place" if a.in_place else None
    u = adopt(ctx, a.pane, name=a.as_, role=a.role, mode=mode, wait=a.wait, force=a.force)
    if ctx.dry_run:
        from ..model import Activity, Observation
        act, obs = Activity(), Observation(session_id=u.session_id)
    else:
        _, _, act, obs = units._snapshot(u.name)
    return {"unit": unit_json(u, act, obs), "target": u.target, "session_id": u.session_id,
            "mode": "in_place" if u.in_place else "reparent",
            "from": {"server": source[0] if len(source) > 1 else "airship", "pane_id": source[-1]}}


def cmd_release(ctx: Ctx, a: argparse.Namespace) -> dict:
    return release(ctx, a.target)
