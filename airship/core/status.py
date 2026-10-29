"""The shared read model for status, list and show clients."""

from __future__ import annotations


import sys
import json
import select
import contextvars
import queue
import threading
import time
from pathlib import Path
from concurrent.futures import ThreadPoolExecutor
from typing import TYPE_CHECKING

from .. import VERSION, errors, inventory, paths, store, transport, util, runtimes
from ..host import platform, server, tmux
from ..model import Activity, Observation, Unit, PERMISSION_LABELS, PERMISSION_MODES
from . import attachments, state, units, history, decisions, delivery, others, placement, models
from .activity import Poll, unit_activity

if TYPE_CHECKING:
    import argparse
    from ..context import Ctx


def unit_json(u: Unit, act: Activity, obs: Observation) -> dict:
    st = models._refresh_context(None, u.name)
    host_mode = st.get("host_permission", u.permission)
    # Older launches applied role read access inside the adapter, without saving it.
    read_only = st.get("permission_read_only", bool(
        not u.in_place and u.kind == "session" and (st.get("allow") or {}).get("access") == "read"))
    mode = "ask" if read_only else u.permission
    ranks = {m: i for i, m in enumerate(PERMISSION_MODES)}
    out = u.to_json()
    out.update(id=u.id, caps=u.caps.public(), activity=act.activity, reason=act.reason, since=act.since,
               blocked=obs.blocked.to_json() if obs.blocked else None,
               last_message=obs.last_message or st.get("last_message") or st.get("last") or "",
               session_id=obs.session_id or u.session_id,
               model_source=st.get("model_source"), model_warning=st.get("model_warning"),
               ctx_tokens=obs.ctx_tokens if obs.ctx_tokens is not None else st.get("ctx_tokens"), ctx_window=st.get("ctx_window"),
               window_source=st.get("window_source"), ctx_limit=st.get("ctx_limit", u.ctx_limit), ctx_limit_source=st.get("ctx_limit_source"),
               permissions={"mode": mode, "read_only": read_only, "source": st.get("permission_source", "observed" if u.in_place else "host"),
                            "matches_host": mode == host_mode,
                            "exceeds_host": ranks.get(mode, 0) > ranks.get(host_mode, 0),
                            "pending": (st.get("pending") or {}).get("permissions"), "degraded": st.get("permissions_degraded")},
               pending=st.get("pending"), tags=dict(u.tags),
               framework=st.get("framework_status") or {"chips": [], "data": {}},
               result=store.read_json(paths.unit_dir(u.name) / "result.json", None),
               caps_reason="adopted in place: reparent to enable" if u.in_place else st.get("caps_reason"),
               refresh={"phase": st.get("phase") or (st["refresh"].get("phase", "") if isinstance(st.get("refresh"), dict) else ""),
                        "cooldown_until": st.get("cooldown_until")},
               move=st.get("move"), moved_from=st.get("moved_from"), moved_at=st.get("moved_at"), move_notes=st.get("move_notes", []))
    from .queue import _snapshot
    out["queue"] = _snapshot(st)
    rt = runtimes.get(u.runtime) if u.runtime else None
    out["interrupt_supported"] = bool(rt and rt.caps.interrupt)
    out['attachment_support'] = {'files': bool(rt and rt.caps.file_references),
                                 'images': bool(rt and rt.caps.image_references),
                                 'delivery': 'host_reference', 'max_file_bytes': attachments.MAX_FILE,
                                 'max_total_bytes': attachments.MAX_TOTAL, 'max_count': attachments.MAX_COUNT}
    out.pop("permission", None)
    if u.in_place:
        out["caps"]["refresh"] = out["caps"]["restart"] = False
    from ..moves import api
    out.update(api.unit_move_fields(u.name))
    cached = store.read_json(paths.state_dir() / "framework" / "status.json", {}) or {}
    extras = (cached.get("result") or {}).get("units", {}).get(u.name)
    if extras:
        out["framework"] = extras
    return out


def _permission_status(ctx):
    supported, degraded, flags = {}, {}, {}
    for name in runtimes.names():
        adapter = runtimes.get(name)
        supported[name] = []
        for mode in PERMISSION_MODES:
            try:
                argv = adapter.permission_argv(mode, "tui")
                flags.setdefault(name, {})[mode] = argv
                supported[name].append(mode)
            except Exception as e:
                if mode == ctx.host.mode:
                    degraded[name] = util.one_line(e)
    return {**ctx.host.permissions, "mode": ctx.host.mode, "label": PERMISSION_LABELS[ctx.host.mode],
            "policy_stale": ctx.host.permissions.get("policy_stale", False),
            "supported": supported, "degraded": degraded, "flags": flags}


def _collect():
    from .. import config
    from ..context import Ctx
    from ..framework import loader, exec as fw_exec
    cfg = config.load()
    id = inventory.self_id(cfg)
    ctx = Ctx(cfg=cfg, host_id=id)
    ctx.set("host", inventory.get(cfg, id))
    ctx.set("fw", loader.load(cfg))
    fw = ctx.fw
    if not fw.status.exec:
        return
    path = paths.state_dir() / "framework" / "status.json"
    try:
        result = fw_exec.call(fw, fw.status.exec, "status.collect",
                              {"units": [u.to_json() | {"result": store.read_json(paths.unit_dir(u.name) / "result.json", None)}
                                         for u in units.list_units()]}, timeout=fw.status.timeout_s)
        def collected(current):
            result["errors"] = (current.get("result") or {}).get("errors", [])
            return {"ts": util.now(), "result": result}
        store.update_json(path, collected)
    except Exception as e:
        util.log(f"status.collect: {e}")


def _schedule_collect(ctx, cache):
    if not ctx.fw.status.exec or util.now() - cache.get("ts", 0) < ctx.fw.status.ttl_s:
        return
    path = paths.state_dir() / "framework" / "status.json"
    with store.locked(store.lock_path(path)):
        current = store.read_json(path, {}) or {}
        if util.now() - current.get("requested_at", 0) < max(10, ctx.fw.status.timeout_s):
            return
        current["requested_at"] = util.now()
        store.write_json(path, current)
        root = paths.running_zipapp() or Path(__file__).resolve().parents[2]
        script = f"import sys; sys.path.insert(0, {str(root)!r}); from airship.core.status import _collect; _collect()"
        util.spawn_detached([sys.executable, "-c", script], paths.logs_dir() / "framework.log")


def host_status(ctx, brief: bool = False) -> dict:
    from . import notify
    if ctx.client == "app":
        notify._app_seen()
    poll = Poll.take()
    if brief:
        poll.budget = 0
    local_units = units.list_units(poll=poll)
    ctx._airship_poll = poll
    try:
        cap = placement.capacity(ctx, ctx.host_id)
    finally:
        del ctx._airship_poll
    metrics = platform.metrics()
    host = {"id": ctx.host_id, "label": ctx.host.display, "reachable": True,
            "version": VERSION, "metrics": metrics, "capacity": cap.to_json(),
            "permissions": _permission_status(ctx)}
    if brief:
        return host
    if not ctx.dry_run:
        delivery._reconcile_answers()
    opened = decisions.open_()
    rows = {(r.socket, r.pane_id): r for r in poll.rows()}
    unit_rows = []
    from . import notify
    for u in local_units:
        st = state.get(u.name) or {}
        row = rows.get((u.socket, u.pane_id))
        asks = [d for d in opened if d.asker.get("unit") == u.name]
        act, obs = unit_activity(u, poll.view(row) if row else None, st, asks)
        if obs.session_id and obs.session_id != u.session_id:
            with store.locked(store.lock_path(paths.unit_state(u.name))):
                current = state.get(u.name) or {}
                if current and all(current.get(k) == st.get(k) for k in ("launch_id", "session_id", "pane_pid")):
                    state.update(u.name, session_id=obs.session_id)
        data = unit_json(u, act, obs)
        data["permissions"]["matches_host"] = data["permissions"]["mode"] == ctx.host.mode
        data["permissions"]["exceeds_host"] = PERMISSION_MODES.index(data["permissions"]["mode"]) > PERMISSION_MODES.index(ctx.host.mode)
        unit_rows.append(data)
        with store.locked(store.lock_path(paths.unit_state(u.name))):
            current = state.get(u.name) or {}
            if all(current.get(k) == st.get(k) for k in ("blocked", "state", "launch_id", "pane_pid")):
                if obs.blocked:
                    notify._clear(f"blocked:{u.name}:", keep=f"blocked:{u.name}:{obs.blocked.fingerprint}")
                    notify._emit("blocked", f"{u.name} needs you", obs.blocked.text, unit=u.name, host=ctx.host_id,
                                 fingerprint=obs.blocked.fingerprint, data=obs.blocked.to_json())
                else:
                    notify._clear(f"blocked:{u.name}:")
    other = others.other_rows(poll)
    for row in other:
        if row["blocked"]:
            notify._clear(f"blocked:{row['id']}:", keep=f"blocked:{row['id']}:{row['blocked']['fingerprint']}")
            notify._emit("blocked", f"{row['name']} needs you", row["blocked"]["text"], unit=row["id"], host=ctx.host_id,
                         fingerprint=row["blocked"]["fingerprint"], data=row["blocked"])
        else:
            notify._clear(f"blocked:{row['id']}:")
    from ..moves import api
    cache = store.read_json(paths.state_dir() / "framework" / "status.json", {}) or {}
    _schedule_collect(ctx, cache)
    cached = cache.get("result", {})
    cached["ts"] = cache.get("ts")
    from .usage import host_usage
    host["usage"] = host_usage(ctx)
    host.update(ts=util.now(), stale_s=0, os=platform.os_name(), units=unit_rows, other=other,
                decisions=[decisions._public(d) for d in opened], history=[r.to_json() for r in history.records(limit=20)],
                moves=api.host_moves(ctx), events=store.read_jsonl(paths.events_file(), limit=50),
                framework={"identity": ctx.fw.identity, "chips": cached.get("host", cached).get("chips", []), "data": cached.get("host", cached).get("data", {}),
                           "errors": cached.get("errors", []), "warnings": list(ctx.fw.warnings),
                           "stale_s": max(0, util.now() - cached["ts"]) if cached.get("ts") else 0},
                roster_at=(store.read_json(paths.state_dir() / "roster.json", {}) or {}).get("at"),
                config_stale=bool((store.read_json(paths.host_file(), {}) or {}).get("config_stale")),
                truncated=poll.truncated, error=None,
                tmux={"version": ".".join(map(str, tmux.version() or ())), "server": server.status(),
                      "watched": [{"name": srv.name, "socket": srv.socket_path, "running": srv.running(),
                                   "panes": sum(r.socket == srv.socket_path for r in poll.rows())}
                                  for srv in poll.servers.values() if srv.socket_path != tmux.managed(ctx.cfg).socket_path]})
    if ctx.client == "app":
        store.update_json(paths.state_dir() / "app_seen.json", lambda _: {"ts": util.now()})
    poll._save()
    return host


def _status(ctx, hosts, brief=False):
    cache_path = paths.state_dir() / "status-cache.json"
    cached = store.read_json(cache_path, {}) or {}
    def read(id):
        h = inventory.get(ctx.cfg, id)
        try:
            if inventory.is_local(ctx.cfg, id):
                row = host_status(ctx, brief)
            else:
                env = transport.call(ctx.cfg, id, ["status", "--json", *(["--brief"] if brief else [])])
                if not env.ok:
                    raise errors.AirshipError.from_json(env.error, data=env.data)
                row = next(r for r in env.data["hosts"] if r["id"] == id)
            return row
        except errors.AirshipError as e:
            old = cached.get(id, {})
            answered = next((r for r in (e.data or {}).get("hosts", []) if r.get("id") == id), {})
            if answered.get("error"):
                e = errors.AirshipError.from_json(answered["error"])
            return {**old, **answered, "id": id, "label": h.display, "reachable": e.kind != "unreachable",
                    "stale_s": 0 if answered else max(0, util.now() - old.get("ts", util.now())), "error": e.to_json()}
    with ThreadPoolExecutor(max_workers=max(1, len(hosts))) as pool:
        rows = list(pool.map(read, hosts))
    if not brief:
        fresh = {r["id"]: r for r in rows if r.get("reachable") and not r.get("error")}
        store.update_json(cache_path, lambda cur: {**(cur or {}), **fresh})
    return {"ts": util.now(), "hosts": rows}


def status(ctx, hosts: list[str]) -> dict:
    return _status(ctx, hosts)


def watch(ctx, hosts: list[str], interval: float) -> None:
    if interval < 2:
        raise errors.usage("watch interval must be at least 2 seconds", "invalid_value")
    stopped, updates = threading.Event(), queue.Queue()
    local = [h for h in hosts if inventory.is_local(ctx.cfg, h)]
    peers = [h for h in hosts if h not in local]
    threads, remote = [], {}
    controls = {host: queue.Queue() for host in peers}
    class Closed(Exception):
        pass
    def follow(host):
        def received(frame):
            if stopped.is_set():
                raise Closed()
            event = frame.get("event", frame)
            if event.get("type") == "host":
                row = event.get("data")
                if isinstance(row, dict) and row.get("id") == host:
                    updates.put((host, row))
            elif event.get("type") == "host_error":
                error = event.get("error") or {}
                updates.put((host, {"id": host, "reachable": error.get("kind", "unreachable") != "unreachable", "error": error}))
        while not stopped.is_set():
            try:
                result = transport.stream(ctx.cfg, host, ["status", "--watch", "--interval", str(interval), "--json"],
                                          on_event=received, input=controls[host], cancel=stopped)
                error = result.error or errors.unreachable("status stream ended").to_json()
            except Closed:
                return
            except Exception as e:
                error = errors.unreachable(str(e)).to_json()
            updates.put((host, {"id": host, "reachable": error.get("kind", "unreachable") != "unreachable", "error": error}))
            if stopped.wait(interval):
                return
    for host in peers:
        context = contextvars.copy_context()
        thread = threading.Thread(target=context.run, args=(follow, host), daemon=True)
        thread.start()
        threads.append(thread)
    try:
        _watch_loop(ctx, local, interval, updates, remote, controls)
    finally:
        stopped.set()
        deadline = time.monotonic() + 1
        for thread in threads:
            thread.join(max(0, deadline - time.monotonic()))


def _watch_loop(ctx, local, interval, updates, remote, controls=None):
    previous = {}
    force = False
    stdin = ctx.stdin
    while True:
        rows = status(ctx, local)["hosts"] if local else []
        while True:
            try:
                host, row = updates.get_nowait()
                remote[host] = row
            except queue.Empty:
                break
        for row in [*rows, *remote.values()]:
            host, ts = row["id"], util.now()
            if not row.get("reachable") or row.get("error"):
                ctx.emit({"type": "host_error", "host": host, "ts": ts, "error": row.get("error")})
                previous.pop(host, None)
                continue
            stable = {k: v for k, v in row.items() if k not in ("ts", "stale_s")}
            stable["framework"] = {k: v for k, v in row.get("framework", {}).items() if k != "stale_s"}
            stable["decisions"] = [{k: v for k, v in d.items() if k != "age_s"} for d in row.get("decisions", [])]
            value = json.dumps(stable, sort_keys=True)
            if force or previous.get(host) != value:
                ctx.emit({"type": "host", "host": host, "ts": ts, "data": row})
            else:
                ctx.emit({"type": "host_beat", "host": host, "ts": ts})
            previous[host] = value
        force = False
        if stdin is not None:
            try:
                readable, _, _ = select.select([stdin], [], [], interval)
                if readable:
                    line = stdin.readline()
                    if line:
                        force = line.strip() in ("refresh", b"refresh")
                        if force:
                            for control in (controls or {}).values():
                                control.put("refresh\n")
                            continue
                    else:
                        stdin = None
                else:
                    continue
            except (OSError, ValueError, TypeError):
                stdin = None
        util.sleep(interval)


def _hosts(ctx, a):
    want = getattr(a, "host", None)
    if want == "all":
        return inventory._routable_ids(ctx.cfg)
    return [inventory.get(ctx.cfg, want).id] if want and want != "auto" else [ctx.host_id]


def cmd_status(ctx: Ctx, a: argparse.Namespace) -> dict:
    hosts = _hosts(ctx, a)
    if a.watch:
        if ctx.stdin is None:
            ctx.stdin = getattr(sys.stdin, "buffer", sys.stdin)
        watch(ctx, hosts, a.interval)
    data = _status(ctx, hosts, a.brief)
    failures = {r["id"]: r.get("error") for r in data["hosts"] if not r.get("reachable") or r.get("error")}
    if failures:
        raise errors.AirshipError("partial", "some hosts could not be checked", data=data, details={"hosts": failures})
    return data


def cmd_ls(ctx: Ctx, a: argparse.Namespace) -> dict:
    data = status(ctx, _hosts(ctx, a))
    rows = [u for h in data["hosts"] for u in h.get("units", [])]
    rows = [u for u in rows if (not a.role or u.get("role") == a.role) and
            (not a.parent or u.get("parent") == a.parent) and
            (not a.dead or u.get("activity") in ("stopped", "done", "failed"))]
    result = {"units": rows, "other": [u for h in data["hosts"] for u in h.get("other", [])] if a.other else []}
    failures = {h["id"]: h.get("error") for h in data["hosts"] if not h.get("reachable") or h.get("error")}
    if failures:
        raise errors.AirshipError("partial", "some hosts could not be checked", data=result, details={"hosts": failures})
    return result
