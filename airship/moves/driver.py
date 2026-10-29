"""Detached controller driver, authoritative-record recovery and move commands."""
from __future__ import annotations

import json
import os
import threading
from typing import TYPE_CHECKING

from .. import errors, inventory, paths, store, transport, util
from ..model import Capacity, Check
from . import checks, records

if TYPE_CHECKING:
    import argparse
    from ..context import Ctx



def _argv(op, move_id, args=None):
    return ["_move", op, move_id, json.dumps(args or {}, separators=(",", ":"))]


def _call(ctx, host, op, move_id, args=None, *, missing=False, retry=True):
    end = util.monotonic() + float(records._options(ctx).get("transport_window_s", 600))
    delay = 2
    while True:
        try:
            env = transport.call(ctx.cfg, host, ["_move", op, move_id, "-"],
                                 input=json.dumps(args or {}, separators=(",", ":")), timeout=60)
        except (OSError, TimeoutError) as exc:
            env = None
            message = util.one_line(exc)
        else:
            message = (env.error or {}).get("message", f"{host} unreachable")
        kind = transport.classify(env)
        if kind == "ok":
            return env.data or {}
        if missing and env and (env.error or {}).get("code") == "move_not_found":
            return {}
        if kind != "unknown":
            raise errors.AirshipError.from_json(env.error or {"kind": "internal"}, data=env.data)
        if not retry:
            # Preflight has no ambiguous write to reconcile. Return its read failure
            # immediately; the transport retry window belongs to protocol mutations.
            raise errors.unreachable(message, details={"host": host, "op": op})
        if util.monotonic() >= end:
            raise errors.unreachable(message, hint=f"airship move resume {move_id}",
                                     details={"host": host, "op": op, "unknown": True})
        util.sleep(min(delay, end - util.monotonic()))
        delay = min(delay * 2, 60)


def _hosts(ctx):
    return [h.id for h in inventory.hosts(ctx.cfg)]


def _discover(ctx, move_id, *, persist=True):
    cache = records.load(move_id, "drive")
    if cache and cache.get("src") and cache.get("dst"):
        return cache
    found = []
    for host in _hosts(ctx):
        try:
            data = _call(ctx, host, "show", move_id, missing=True)
        except errors.AirshipError as exc:
            if exc.kind != "unreachable":
                raise
            continue
        for side in ("src", "dst"):
            if data.get(side):
                found.append(data[side])
    if not found:
        raise errors.not_found(f"no move {move_id}", "move_not_found")
    rec = next((r for r in found if r["side"] == "src"), found[0])
    cache = {"id": move_id, "src": rec.get("source") or rec.get("host"), "dst": rec["to"],
             "unit": rec.get("unit") or rec.get("name"), "opts": rec.get("opts", {}),
             "spec": rec.get("spec", {}), "report": rec.get("report", {}),
             "source_facts": rec.get("source_facts") or rec.get("report", {}).get("source_facts", {}),
             "forced_dest_down": rec.get("forced_dest_down"), "reconciled": rec.get("reconciled"),
             "self_heal_min": rec.get("self_heal_min", 30),
             "started": rec.get("started_at") or rec.get("created_at") or rec.get("created"),
             "log": str(paths.move_file(move_id, ".drive.log"))}
    if not isinstance(cache["started"], (float, int)):
        cache["started"] = util.now()
    if persist:
        records.save(move_id, "drive", cache)
    return cache


def _show_side(ctx, host, side, move_id, driver=None):
    data = _call(ctx, host, "show", move_id, {"driver": driver} if driver else {}, missing=True)
    if host != ctx.host_id:
        cursors = getattr(ctx, "_move_event_cursors", {})
        cursor = cursors.get((move_id, host), 0)
        events = data.get("events", [])
        for event in events[cursor:]:
            records.append_event(move_id, event)
        cursors[(move_id, host)] = len(events)
        ctx._move_event_cursors = cursors
    return data.get(side)


def _result(cache, src=None, dst=None, outcome="moved"):
    src, dst = src or {}, dst or {}
    return {"move_id": cache["id"], "unit": cache["unit"], "from": cache["src"], "to": cache["dst"],
            "outcome": outcome, "target": dst.get("target") or "",
            "session_id": dst.get("session_id") or (dst.get("manifest", {}).get("session") or {}).get("id")
                          or cache.get("spec", {}).get("session_id"),
            "seconds": max(0, util.now() - int(cache.get("started") or util.now())),
            "phases": _timings(src, dst), "report": cache.get("report", {}),
            "notes": list(src.get("notes", [])) + list(dst.get("notes", [])),
            "left_behind": cache.get("report", {}).get("plan", {}).get("workspace", {}).get("left_behind", [])}


def _timings(src, dst):
    times = sorted(src.get("phases", []) + dst.get("phases", []), key=lambda x: x[1])
    return [{"name": name, "ms": max(0, (times[i + 1][1] if i + 1 < len(times) else util.now()) - ts) * 1000}
            for i, (name, ts) in enumerate(times)]


def _outcome(cache, kind, src=None, dst=None, *, message=None, cause=None):
    src, dst = src or {}, dst or {}
    failure = dst.get("error") or src.get("error") or src.get("terminal_error") or {}
    details = {"move_id": cache["id"], "outcome": kind, "source": cache["src"], "dest": cache["dst"],
               "source_state": src.get("state", "unreachable"), "dest_state": dst.get("state", "unreachable"),
               "failed_phase": dst.get("failed_phase") or src.get("failed_phase") or cache.get("phase"),
               "work": f"intact on {cache['src']}", "next": "resume", "self_heal_at": None}
    if cause:
        details["cause"] = cause
    if kind == "frozen" and src.get("state") in records.PRE_FENCE:
        details["self_heal_at"] = int(((src.get("driver") or {}).get("beat") or util.now()) +
            float(src.get("self_heal_min", cache.get("self_heal_min", 30))) * 60)
    summary = f"move {cache['id']}: {kind.replace('_', ' ')}"
    if failure.get("message"):
        summary += ": " + failure["message"]
    return errors.AirshipError(kind, message or summary,
                               code="move_cancelled" if kind == "not_ready" else None,
                               hint=failure.get("hint") or f"airship move resume {cache['id']}", details=details,
                               data=_result(cache, src, dst, "cancelled" if kind == "not_ready" else kind))


def _abort(ctx, cache):
    rec = _call(ctx, cache["dst"], "abort", cache["id"], missing=True)
    if rec and (rec.get("state") not in ("aborted", "expired") or not rec.get("abort_complete", False)):
        raise _outcome(cache, "frozen", dst=rec, message="destination death is not confirmed")
    return rec


def _roll_back(ctx, cache, src, dst=None, *, cause="transient", abort=True, failure=None):
    if src.get("state") in ("verified", "released"):
        raise _outcome(cache, "release_pending", src, dst)
    confirmed = False
    if abort:
        try:
            dst = _abort(ctx, cache)
            confirmed = True
        except errors.AirshipError:
            # Before the fence D cannot run, so local rollback is safe even if D vanished.
            if src.get("state") not in records.PRE_FENCE:
                raise _outcome(cache, "frozen", src, dst)
    elif dst and dst.get("state") in ("aborted", "expired"):
        if not dst.get("abort_complete"):
            dst = _abort(ctx, cache)
        confirmed = True
    try:
        error = failure.to_json() if failure else (dst or {}).get("error") or src.get("error")
        src = _call(ctx, cache["src"], "rollback", cache["id"], {"dest_abort_confirmed": confirmed,
                    "failed_phase": (dst or {}).get("failed_phase") or src.get("failed_phase") or cache.get("phase"),
                    "error": error, "hint": (error or {}).get("hint") or
                        f"airship move check {cache['src']}:{cache['unit']} --to {cache['dst']}"})
    except errors.AirshipError as exc:
        raise _outcome(cache, "frozen", src, dst, message=exc.message) from exc
    raise _outcome(cache, "rolled_back" if src.get("state") == "rolled_back" else "not_ready",
                   src, dst, cause=cause)


def _transfer(ctx, cache, src):
    last = None
    for attempt in range(3):
        try:
            results = transport.pipe(ctx.cfg, cache["src"], _argv("send", cache["id"]), cache["dst"],
                                     _argv("recv", cache["id"], {"manifest_sha256": src["manifest_sha256"]}),
                                     timeout=1800)
            if all(transport.classify(r) == "ok" for r in results):
                return
            last = "; ".join((r.error or {}).get("message", "transfer interrupted") for r in results if not r.ok)
        except (OSError, TimeoutError) as exc:
            last = util.one_line(exc)
        records.append_event(cache["id"], {"phase": "transfer", "status": "warn", "msg": last})
        if attempt < 2:
            util.sleep(2 ** (attempt + 1))
    raise errors.refused(last or "transfer failed", "preflight_failed")


def _dest_check(ctx, cache):
    result = _call(ctx, cache["dst"], "check-dest", cache["id"], {"spec": cache["spec"], "opts": {
        **cache.get("opts", {}), "move_id": cache["id"], "source_facts": cache.get("source_facts", {})}})
    opts = cache.get("opts", {})
    cs = [c.to_json() for c in checks.apply_leave([Check.from_json(c) for c in result.get("checks", [])],
                                                opts.get("leave", []), bool(opts.get("strict")))]
    if any(c.get("level") == "fail" for c in cs):
        raise _check_failure({"checks": cs, "verdict": "fail"})
    return {"to": cache["dst"], "ts": util.now(), "checks": cs,
            "have": result.get("facts", {}).get("have", [])}


def _save_terminal(cache, data=None, err=None):
    cache["done"] = util.now()
    cache["result"] = data if err is None else err.data
    cache["error"] = err.to_json() if err else None
    records.save(cache["id"], "drive", cache)


def _drive_loop(ctx, cache):
    move_id = cache["id"]
    driver = {"host": ctx.host_id, "pid": os.getpid(), "node": records._node(),
              "take_over": cache.pop("take_over", False)}
    last_src = {"state": cache["source_state"]} if cache.get("source_state") else None
    last_dst = {"state": cache["dest_state"]} if cache.get("dest_state") else None
    verified_retry = False
    while True:
        try:
            src = _show_side(ctx, cache["src"], "src", move_id, driver)
        except errors.AirshipError as exc:
            if exc.kind != "unreachable":
                raise
            try:
                dst = _show_side(ctx, cache["dst"], "dst", move_id)
            except errors.AirshipError as dest_error:
                if dest_error.kind != "unreachable":
                    raise
                if last_dst and last_dst["state"] in ("verified", "live", "committed"):
                    raise _outcome(cache, "release_pending", last_src, last_dst) from exc
                if last_src:
                    raise _outcome(cache, "frozen", last_src) from exc
                raise exc
            if dst and dst.get("state") in ("verified", "live", "committed"):
                if dst["state"] == "verified":
                    _call(ctx, cache["dst"], "commit", move_id)
                raise _outcome(cache, "release_pending", last_src, dst)
            if dst and dst.get("state") in ("staged", "prepared", "starting"):
                if not last_src:
                    fenced = dst["state"] == "starting" or dst.get("fence", {}).get("state") == "committing"
                    last_src = {"state": "committing" if fenced else "snapshotted",
                                "driver": {"beat": dst.get("manifest", {}).get("source_stopped_at", util.now())}}
                try:
                    _abort(ctx, cache)
                except errors.AirshipError:
                    pass
            elif last_src and last_src["state"] in records.PRE_FENCE:
                try:
                    _abort(ctx, cache)
                except errors.AirshipError:
                    pass
            raise _outcome(cache, "frozen", last_src, dst) if last_src else exc
        last_src = src
        if src:
            driver["take_over"] = False
        try:
            dst = _show_side(ctx, cache["dst"], "dst", move_id, driver)
        except errors.AirshipError as exc:
            if exc.kind != "unreachable":
                raise
            if src and src["state"] == "released":
                data = _result(cache, src, last_dst)
                cache["finalize_pending"] = True
                data["notes"].append("destination finalize pending; the tick retries")
                return data
            if src and src["state"] in records.PRE_FENCE:
                _roll_back(ctx, cache, src, last_dst, abort=False, failure=exc)
            if src and src["state"] in ("committing", "rolling_back"):
                raise _outcome(cache, "frozen", src, last_dst)
            if src and src["state"] in ("rolled_back", "cancelled"):
                raise _outcome(cache, "rolled_back" if src["state"] == "rolled_back" else "not_ready", src)
            if src:
                _call(ctx, cache["src"], "cancel", move_id)
            raise exc
        last_dst = dst
        if src is None:
            if dst and dst.get("state") in ("aborted", "expired"):
                raise _outcome(cache, "not_ready", src, dst)
            if dst and dst.get("state") not in ("reserved", "aborted", "expired"):
                raise _outcome(cache, "frozen", src, dst, message="source record is missing; change nothing")
            if dst is None:
                _call(ctx, cache["dst"], "reserve", move_id, {"source": cache["src"], "spec": cache["spec"],
                      "opts": cache.get("opts", {}), "report": cache.get("report", {}), "source_facts": cache.get("source_facts", {})})
            try:
                dest_check = _dest_check(ctx, cache)
            except errors.AirshipError:
                try:
                    _abort(ctx, cache)
                except errors.AirshipError:
                    pass
                raise
            cache["phase"] = "quiesce"
            records.save(move_id, "drive", cache)
            try:
                _call(ctx, cache["src"], "export", move_id, {"unit": cache["unit"], "to": cache["dst"],
                      "spec": cache["spec"], "opts": cache.get("opts", {}), "driver": driver,
                      "report": cache.get("report", {}), "source_facts": cache.get("source_facts", {}),
                      "dest_check": dest_check})
            except errors.AirshipError as exc:
                if exc.kind != "unreachable":
                    raise
                # The first lost export reply may already have stopped S. A missing cache
                # state is not proof that nothing changed.
                try:
                    fresh = _show_side(ctx, cache["src"], "src", move_id)
                except errors.AirshipError as source_error:
                    if source_error.kind != "unreachable":
                        raise
                    raise _outcome(cache, "frozen", dst=dst,
                                   message="source export outcome is unknown; resume to reconcile") from exc
                if fresh:
                    continue
                raise exc
            continue
        if src["state"] in ("cancelled", "rolled_back") and dst and dst["state"] in ("reserved", "staged", "prepared", "starting"):
            _abort(ctx, cache)
            continue
        if src.get("reconciled") and dst and dst.get("reconciled"):
            keep = src["reconciled"]["keep"]
            if keep == cache["src"]:
                raise _outcome(cache, "rolled_back", src, dst, cause="destination")
            return _result(cache, src, dst)
        action = records._next_action(src["state"], dst["state"] if dst else None)
        cache.update(source_state=src["state"], dest_state=dst["state"] if dst else None, phase=action)
        records.save(move_id, "drive", cache)
        if action == "done":
            if src["state"] == "rolled_back":
                raise _outcome(cache, "rolled_back", src, dst, cause="destination" if (dst or {}).get("error") else "transient")
            if src["state"] == "cancelled" and src.get("outcome") != "finished":
                if src.get("terminal_error"):
                    raise errors.AirshipError.from_json(src["terminal_error"], data=_result(cache, src, dst, "cancelled"))
                raise _outcome(cache, "not_ready", src, dst)
            return _result(cache, src, dst, "finished" if src.get("outcome") == "finished" else "moved")
        if action in ("anomaly", "reconcile"):
            _notify_anomaly(ctx, cache, src, dst, reconcile=action == "reconcile")
            raise _outcome(cache, "frozen", src, dst, message="inconsistent move records; operator recovery required")
        if src.get("job_status") == "failed" and src["state"] in ("leased", "quiescing"):
            if src.get("freeze_intent_at"):
                _roll_back(ctx, cache, src, dst)
            err = errors.AirshipError.from_json(src.get("error") or {"kind": "internal"})
            if err.kind == "internal":
                err = errors.not_ready(err.message, "blocked_wait", hint=f"airship move {cache['src']}:{cache['unit']} --to {cache['dst']}")
            _call(ctx, cache["src"], "cancel", move_id, {"terminal_error": err.to_json()})
            if dst:
                _abort(ctx, cache)
            raise err
        if dst and dst["state"] == "verified" and dst.get("job_status") == "failed":
            if verified_retry:
                error = dst.get("error") or {}
                raise _outcome(cache, "release_pending", src, dst, message=error.get("message"))
            verified_retry = True
        if (src.get("job_status") == "failed" and src["state"] in records.PRE_FENCE) or \
                (dst and dst.get("job_status") == "failed" and dst["state"] not in ("verified", "live", "committed")):
            _roll_back(ctx, cache, src, dst, cause="destination" if dst and dst.get("error") else "transient")
        try:
            if action in ("export", "snapshot"):
                if dst is None:
                    _call(ctx, cache["dst"], "reserve", move_id, {"source": cache["src"], "spec": src["spec"], "opts": src.get("opts", {})})
                args = {"driver": driver}
                if src["state"] in ("leased", "quiescing"):
                    proof = src.get("dest_check") or {}
                    args["dest_check"] = _dest_check(ctx, cache) if util.now() - proof.get("ts", 0) >= 20 else proof
                _call(ctx, cache["src"], "export", move_id, args)
                util.sleep(2)
            elif action == "transfer":
                if dst is None:
                    _call(ctx, cache["dst"], "reserve", move_id, {"source": cache["src"], "spec": src["spec"], "opts": src.get("opts", {})})
                _transfer(ctx, cache, src)
            elif action == "prepare":
                _call(ctx, cache["dst"], "prepare", move_id)
                util.sleep(2)
            elif action == "fence":
                _call(ctx, cache["src"], "fence", move_id, {"driver": driver})
            elif action == "commit":
                _call(ctx, cache["dst"], "commit", move_id, {"fence": src})
                util.sleep(2)
            elif action == "release":
                _call(ctx, cache["src"], "release", move_id, {"dest": dst})
            elif action == "finalize":
                if dst is None:
                    return _result(cache, src, dst)
                _call(ctx, cache["dst"], "finalize", move_id)
            elif action == "cancel":
                _call(ctx, cache["src"], "cancel", move_id)
            elif action == "abort":
                _abort(ctx, cache)
            elif action in ("rollback", "abort_rollback"):
                _roll_back(ctx, cache, src, dst, abort=action == "abort_rollback")
        except errors.AirshipError as exc:
            if exc.kind in ("rolled_back", "frozen", "release_pending", "in_progress"):
                raise
            # A lost reply can mean the commit point was reached. Re-read before cleanup.
            try:
                fresh_dst = _show_side(ctx, cache["dst"], "dst", move_id)
            except errors.AirshipError:
                fresh_dst = None
            if fresh_dst and fresh_dst["state"] in ("verified", "live", "committed"):
                if action == "release":
                    raise _outcome(cache, "release_pending", src, fresh_dst)
                if exc.kind != "unreachable":
                    raise _outcome(cache, "release_pending", src, fresh_dst, message=exc.message)
                continue
            if action in ("release", "finalize"):
                raise _outcome(cache, "release_pending", src, dst)
            try:
                src = _show_side(ctx, cache["src"], "src", move_id) or src
            except errors.AirshipError as source_error:
                if source_error.kind == "unreachable":
                    raise _outcome(cache, "frozen", src, fresh_dst) from exc
                raise
            if exc.kind == "unreachable" and src["state"] == "committing":
                raise _outcome(cache, "frozen", src, dst)
            if src["state"] in (*records.PRE_FENCE, "committing", "rolling_back"):
                _roll_back(ctx, cache, src, fresh_dst, cause="destination" if action == "commit" else "transient", failure=exc)
            if src["state"] in ("leased", "quiescing"):
                if src.get("freeze_intent_at"):
                    _roll_back(ctx, cache, src, fresh_dst, failure=exc)
                _call(ctx, cache["src"], "cancel", move_id, {"terminal_error": exc.to_json()})
                _abort(ctx, cache)
            raise


def _notify_anomaly(ctx, cache, src, dst, reconcile=False):
    from ..core import notify
    notify.emit("move", "Move frozen", f"Move {cache['id']} has inconsistent records; airship move show {cache['id']}",
                unit=cache.get("unit"), host=ctx.host_id, fingerprint=f"anomaly:{cache['id']}")
    if reconcile and src.get("forced_dest_down"):
        with store.locked(paths.decisions_dir() / ".lock"):
            existing = [doc for p in paths.decisions_dir().glob("d-*.json")
                        if (doc := store.read_json(p, {})).get("asker") == {"kind": "core", "label": "moves"}
                        and doc.get("context") == cache["id"]]
            if existing:
                return
            # Core-generated decisions use the same durable inbox format without agent identity.
            import secrets
            did = "d-" + secrets.token_hex(6)
            store.write_json(paths.decision_file(did), {"id": did, "host": ctx.host_id,
                "asker": {"kind": "core", "label": "moves"}, "created": util.now(), "status": "open",
                "question": f"{cache['unit']} runs on both {cache['src']} and {cache['dst']}. Keep which?",
                "options": [f"Keep {cache['src']}", f"Keep {cache['dst']}"], "context": cache["id"], "delivery": "poll",
                "move_reconcile": {"id": cache["id"], "source": cache["src"], "dest": cache["dst"], "unit": cache["unit"]}})



class _Heartbeat:
    def __init__(self, ctx, cache):
        self.ctx, self.cache = ctx, cache
        self.stop = threading.Event()
        self.thread = threading.Thread(target=self._run, daemon=True)

    def _run(self):
        claim = {"host": self.ctx.host_id, "pid": os.getpid(), "node": records._node()}
        while not self.stop.wait(records.BEAT_S):
            for host in (self.cache["src"], self.cache["dst"]):
                if self.stop.is_set():
                    return
                try:
                    # One bounded call, no retry: the driver owns transport-window decisions.
                    transport.call(self.ctx.cfg, host, _argv("show", self.cache["id"], {"driver": claim}), timeout=15)
                except Exception as exc:
                    util.log(f"move heartbeat {self.cache['id']}: {util.one_line(exc)}")

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *exc):
        self.stop.set()
        self.thread.join(timeout=0.1)

def drive(ctx, move_id: str) -> dict:
    """Run the driver loop over the resume decision table until terminal; returns the outcome."""
    cache = _discover(ctx, move_id)
    with records._job_lock(move_id, "drive") as acquired:
        if not acquired:
            raise errors.AirshipError("in_progress", f"move {move_id} already has a driver", code="move_lease_held",
                                      hint=f"airship move wait {move_id}")
        cache.update(pid=os.getpid(), driver_host=ctx.host_id)
        cache.pop("done", None)
        records.save(move_id, "drive", cache)
        try:
            with _Heartbeat(ctx, cache):
                result = _drive_loop(ctx, cache)
        except errors.AirshipError as exc:
            _save_terminal(cache, err=exc)
            raise
        except Exception as exc:
            message = "move driver failed: " + util.one_line(exc)
            src = {"state": cache.get("source_state")} if cache.get("source_state") else None
            dst = {"state": cache.get("dest_state")} if cache.get("dest_state") else None
            if cache.get("dest_state") in ("verified", "live", "committed"):
                err = _outcome(cache, "release_pending", src, dst, message=message)
            elif cache.get("source_state") in (*records.PRE_FENCE, "committing", "rolling_back"):
                err = _outcome(cache, "frozen", src, dst, message=message)
            else:
                err = errors.not_ready(message, "blocked_wait", hint=f"airship move resume {move_id}")
            _save_terminal(cache, err=err)
            raise err from exc
        _save_terminal(cache, data=result)
        return result


def _opts(a):
    out = {k: v for k, v in vars(a).items() if k in (
        "when", "after_blockers", "leave", "carry", "model", "effort", "ctx_limit", "rename", "note", "strict", "fresh")}
    if isinstance(out.get("leave"), str):
        out["leave"] = [s for s in out["leave"].split(",") if s]
    return out


def _verdict(cs):
    levels = {c["level"] for c in cs}
    return "fail" if "fail" in levels else "wait" if "wait" in levels else "warn" if "warn" in levels else "ok"



def _plan(source, dest, spec, opts):
    ws, session, shared = source.get("ws", {}), source.get("session", {}), source.get("shared", {})
    df, ds = dest.get("dest", {}), dest.get("session", {})
    strategy = opts.get("carry", "auto")
    if strategy == "auto":
        strategy = ds.get("strategy") or session.get("strategy", "fresh")
    if strategy == "restart":
        strategy = "fresh"
    processes = {p.get("pid"): p for p in spec.get("procs", [])}
    stops = [str(processes.get(pid, {}).get("args") or f"pid {pid}") for pid in shared.get("children", [])]
    jobs = ws.get("deps", [])
    deps = [j.get("cmd") or " ".join(j.get("argv", [])) + (f" ({j['dir']})" if j.get("dir") else "") for j in jobs]
    return {"session": {"runtime": spec.get("runtime"), "strategy": strategy, "id": session.get("id"), "bytes": session.get("bytes", 0)},
            "workspace": {**ws, "lands_at": df.get("lands_at"),
                          "path_map": dest.get("plan", {}).get("workspace", {}).get("path_map", df.get("path_map", {}))},
            "deps": deps, "stops": stops, "waits_for": list(shared.get("hard_wait", [])) +
                        (["idle"] if not shared.get("idle", True) and opts.get("when", "idle") != "now" else []),
            "model": ds.get("model", {}), "permissions": {"source": spec.get("permission", "ask"), "dest": df.get("permissions", "ask")},
            "decisions": len(source.get("decisions", [])), "estimated_seconds": 0}

def _preflight(ctx, a, move_id):
    source, name = inventory.parse_target(a.target, ctx.cfg, default_host=ctx.host_id)
    source = source or ctx.host_id
    inventory.get(ctx.cfg, source)
    if a.to not in ("auto", "all"):
        inventory.get(ctx.cfg, a.to)
    opts = _opts(a)
    sf = _call(ctx, source, "check-source", move_id, {"unit": name, "opts": opts}, retry=False)
    schecks = checks.apply_leave([Check.from_json(c) for c in sf["checks"]], opts.get("leave", []), bool(opts.get("strict")))
    spec = (sf.get("facts") or {}).get("spec") or (sf.get("facts") or {}).get("unit") or {}
    spec = spec.to_json() if hasattr(spec, "to_json") else dict(spec)
    spec.setdefault("name", name)
    spec.setdefault("host", source)
    opts["source_facts"] = sf.get("facts", {})
    candidates = [h for h in _hosts(ctx) if h != source] if a.to in ("auto", "all") else [a.to]
    hosts = {}
    dest_data = {}
    for dest in candidates:
        try:
            df = _call(ctx, dest, "check-dest", move_id, {"spec": spec, "opts": opts}, retry=False)
            dest_data[dest] = df.get("facts", {})
            dchecks = checks.apply_leave([Check.from_json(c) for c in df["checks"]], opts.get("leave", []), bool(opts.get("strict")))
            cs = [c.to_json() for c in schecks + dchecks]
            hosts[dest] = {"verdict": _verdict(cs), "headline": next(((c.get("detail") or c.get("title") or "preflight failed") for c in cs if c["level"] == "fail"), "ready"),
                           "lands_at": df.get("facts", {}).get("dest", {}).get("lands_at"), "checks": cs,
                           "plan": _plan(sf.get("facts", {}), df.get("facts", {}), spec, opts)}
        except errors.AirshipError as exc:
            if exc.kind != "unreachable":
                raise
            hosts[dest] = {"verdict": "fail", "headline": exc.message, "checks": [{
                "id": "dest.reachable", "level": "fail", "title": "destination unreachable", "detail": exc.message,
                "remedy": f"airship host doctor {dest}", "details": {"exit_code": 7}}]}
    passing = [h for h in candidates if hosts[h]["verdict"] != "fail"]
    if a.to == "auto" and passing:
        caps = {h: Capacity.from_json(dest_data.get(h, {}).get("dest", {}).get("capacity", {})) for h in passing}
        containers = sf.get("facts", {}).get("shared", {}).get("containers", [])
        dest = max(passing, key=lambda h: (bool(containers) and "docker" in caps[h].tags,
                   caps[h].slots - caps[h].used - caps[h].reserved, caps[h].mem_free_pct or 0))
    else:
        dest = candidates[0] if candidates else None
    report = {"unit": f"{source}:{name}", "from": source, "to": dest, "when": opts.get("when", "idle"),
              "source": {"checks": [c.to_json() for c in schecks]}, "hosts": hosts}
    chosen = hosts.get(dest, {"verdict": "fail", "checks": [], "plan": {}})
    report.update({k: chosen.get(k, {}) if k == "plan" else chosen[k] for k in ("verdict", "checks", "plan")})
    setattr(a, "_move_source_facts", sf.get("facts", {}))
    if a.to == "auto":
        report["considered"] = [{"host": host, "verdict": row["verdict"], "headline": row["headline"]}
                                for host, row in hosts.items()]
    report["source_facts"] = sf.get("facts", {})
    report["dest_facts"] = dest_data.get(dest, {})
    return report, spec


def _check_failure(report):
    fails = [c for c in report.get("checks", []) if c.get("level") == "fail"]
    code = next((c.get("details", {}).get("exit_code") for c in fails if c.get("details", {}).get("exit_code") in (3, 7)), None)
    if any(c.get("id") in ("dest.reachable", "reachable") for c in fails):
        code = 7
    elif any(c.get("id") in ("dest.capacity", "capacity") for c in fails):
        code = 3
    msg = (fails[0].get("detail") or fails[0].get("title") or "move preflight failed") if fails else "no destination passes preflight"
    return errors.AirshipError(errors.KIND_BY_EXIT[code] if code else "refused", msg,
                               code=None if code else "preflight_failed", details={"report": report},
                               hint=fails[0].get("remedy") if fails else "airship host add")


def _spawn(ctx, cache):
    with records.move_lock(cache["id"]):
        if records._job_running(cache["id"], "drive"):
            return
        argv = paths.self_argv() + _argv("show", cache["id"], {"drive": True})
        try:
            cache["pid"] = util.spawn_detached(argv, paths.move_file(cache["id"], ".drive.log"))
        except OSError as exc:
            raise errors.not_ready("move driver could not start: " + util.one_line(exc), "blocked_wait",
                                   hint=f"airship move resume {cache['id']}") from exc
        records.save(cache["id"], "drive", cache)


def cmd_move(ctx: Ctx, a: argparse.Namespace) -> dict:
    """Handler for `move`."""
    if len(_hosts(ctx)) < 2:
        raise errors.refused("moves need another host", "single_host", hint="airship host add")
    move_id = records.new_id(a.target.split(":")[-1])
    report, spec = _preflight(ctx, a, move_id)
    if report["verdict"] == "fail":
        raise _check_failure(report)
    if ctx.dry_run:
        return {"dry_run": True, "report": report, "from": report["from"], "to": report["to"]}
    opts = _opts(a)
    opts["have"] = report.get("dest_facts", {}).get("have", [])
    source_options = report.get("source_facts", {}).get("options", {})
    opts.update({k: source_options[k] for k in ("framework_jobs", "rehydrate_mode") if k in source_options})
    cache = {"id": move_id, "src": report["from"], "dst": report["to"], "unit": spec["name"],
             "spec": spec, "opts": opts, "report": report, "source_facts": getattr(a, "_move_source_facts", {}), "started": util.now(),
             "self_heal_min": source_options.get("self_heal_min", 30),
             "log": str(paths.move_file(move_id, ".drive.log"))}
    records.save(move_id, "drive", cache)
    _spawn(ctx, cache)
    if getattr(a, "detach", False) or getattr(ctx.caller, "unit", None) == spec["name"]:
        return {"move_id": move_id, "log": cache["log"]}
    return _wait(ctx, move_id, None)


def cmd_move_check(ctx: Ctx, a: argparse.Namespace) -> dict:
    """Handler for `move check`."""
    report, _ = _preflight(ctx, a, records.new_id(a.target.split(":")[-1]))
    return report


def cmd_move_ls(ctx: Ctx, a: argparse.Namespace) -> dict:
    """Handler for `move ls`."""
    from . import api
    moves = api.host_moves(ctx)
    if getattr(a, "recent", False):
        moves = [api._row(mid) for mid in records._ids()]
        moves = [r for r in moves if r and util.now() - r.get("updated", 0) <= 7 * 86400]
    elif getattr(a, "active", False):
        moves = [r for r in moves if r.get("state") == "active"]
    elif getattr(a, "attention", False):
        moves = [r for r in moves if r.get("state") in ("frozen", "release_pending", "rolled_back")]
    return {"moves": moves}


def cmd_move_show(ctx: Ctx, a: argparse.Namespace) -> dict:
    """Handler for `move show`."""
    cache = _discover(ctx, a.id, persist=not ctx.dry_run)
    src = _show_side(ctx, cache["src"], "src", a.id)
    dst = _show_side(ctx, cache["dst"], "dst", a.id)
    retained = paths.moves_dir() / "retained" / a.id
    recovery = [{"label": "Resume move", "command": f"airship move resume {a.id}"},
                {"label": "Roll back source", "command": f"airship move rollback {a.id}"}]
    manifest = (src or {}).get("manifest", {})
    import shlex
    root = retained if (src or {}).get("state") == "released" else paths.move_file(a.id, "")
    entries = manifest.get("files", {})
    files = {entry["path"] for entry in entries} if isinstance(entries, list) else set(entries)
    if "commits.bundle" in files:
        recovery.append({"label": "Recover commits", "command":
            f"git fetch {shlex.quote(str(root / 'commits.bundle'))} 'refs/*:refs/airship/recovery/*'"})
    for file, flags in (("staged.patch", " --index"), ("unstaged.patch", "")):
        if file in files:
            recovery.append({"label": "Recover " + file, "command": f"git apply{flags} {shlex.quote(str(root / file))}"})
    for file in manifest.get("session", {}).get("files", []):
        path = file.get("path") if isinstance(file, dict) else file
        if path:
            recovery.append({"label": "Inspect session transcript", "command": "cat " + shlex.quote(str(root / path))})
    return {"id": a.id, "src_record": src, "dst_record": dst, "report": cache.get("report", {}),
            "events": records._events(a.id), "phases": _timings(src or {}, dst or {}), "recovery": recovery}


def _follow(ctx, move_id, timeout):
    end = None if timeout is None else util.monotonic() + float(timeout)
    offset = 0
    while True:
        cache = _discover(ctx, move_id)
        events = records._events(move_id)
        for ev in events[offset:]:
            ctx.emit(ev)
        offset = len(events)
        if cache.get("done"):
            if cache.get("error"):
                raise errors.AirshipError.from_json(cache["error"], data=cache.get("result"))
            return cache.get("result") or _result(cache)
        if end is not None and util.monotonic() >= end:
            raise errors.AirshipError("in_progress", f"move {move_id} still running", hint=f"airship move wait {move_id}",
                                      details={"move_id": move_id, "state": cache.get("phase", "preflight")})
        util.sleep(0.5)



def _wait(ctx, move_id, timeout):
    try:
        return _follow(ctx, move_id, timeout)
    except KeyboardInterrupt:
        cache = _discover(ctx, move_id)
        return {"move_id": move_id, "outcome": "detached", "log": cache.get("log"),
                "notes": [f"move continues; airship move cancel {move_id} stops it before freeze"]}

def cmd_move_wait(ctx: Ctx, a: argparse.Namespace) -> dict:
    """Handler for `move wait`."""
    return _wait(ctx, a.id, getattr(a, "timeout", None))


def cmd_move_resume(ctx: Ctx, a: argparse.Namespace) -> dict:
    """Handler for `move resume`."""
    cache = _discover(ctx, a.id, persist=not ctx.dry_run)
    try:
        src = _show_side(ctx, cache["src"], "src", a.id)
    except errors.AirshipError as exc:
        if exc.kind != "unreachable" or ctx.dry_run:
            raise
        src = None
    if ctx.dry_run:
        dst = _show_side(ctx, cache["dst"], "dst", a.id)
        return {"move_id": a.id, "dry_run": True, "next": records._next_action((src or {}).get("state"), (dst or {}).get("state"))}
    if src and src["state"] not in records.SRC_TERMINAL and records.lease_live(src) and not getattr(a, "take_over", False):
        raise errors.AirshipError("in_progress", f"move {a.id} has a live driver", code="move_lease_held",
                                  hint=f"airship move wait {a.id}")
    cache["take_over"] = bool(getattr(a, "take_over", False))
    cache.pop("done", None)
    cache.pop("error", None)
    records.save(a.id, "drive", cache)
    _spawn(ctx, cache)
    return _wait(ctx, a.id, None)


def cmd_move_cancel(ctx: Ctx, a: argparse.Namespace) -> dict:
    """Handler for `move cancel`."""
    cache = _discover(ctx, a.id, persist=not ctx.dry_run)
    if ctx.dry_run:
        src = _show_side(ctx, cache["src"], "src", a.id) or {}
        if src.get("state") not in (None, "leased", "quiescing", "cancelled") or src.get("freeze_intent_at"):
            raise errors.refused("freeze has started; use rollback", "past_freeze", hint=f"airship move rollback {a.id}")
        return {"move_id": a.id, "dry_run": True, "outcome": "cancelled"}
    src = _call(ctx, cache["src"], "cancel", a.id, {"unit": cache["unit"], "to": cache["dst"], "spec": cache.get("spec", {})})
    try:
        _abort(ctx, cache)
    except errors.AirshipError as exc:
        if exc.kind != "unreachable":
            raise
    err = _outcome(cache, "not_ready", src)
    _save_terminal(cache, err=err)
    return err.data


def cmd_move_rollback(ctx: Ctx, a: argparse.Namespace) -> dict:
    """Handler for `move rollback`."""
    cache = _discover(ctx, a.id, persist=not ctx.dry_run)
    src = _show_side(ctx, cache["src"], "src", a.id)
    if not src:
        raise errors.not_found("source move record missing", "move_not_found")
    down = getattr(a, "dest_down", None)
    if down:
        from ..core import policy
        policy.require_operator(ctx, bool(getattr(a, "operator", False)))
        if down != cache["dst"]:
            raise errors.usage("--dest-down must name the recorded destination")
    if ctx.dry_run:
        return {"move_id": a.id, "dry_run": True, "source_state": src["state"], "dest_down": down}
    if not down:
        dst = _abort(ctx, cache)
    rec = _call(ctx, cache["src"], "rollback", a.id, {"dest_down": down, "dest_abort_confirmed": not down})
    if down:
        cache["forced_dest_down"] = down
    err = _outcome(cache, "rolled_back" if rec["state"] == "rolled_back" else "not_ready", rec,
                   cause="destination")
    _save_terminal(cache, err=err)
    raise err
