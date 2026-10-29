"""Fast/full host health tick and framework checks."""
from __future__ import annotations


import fcntl
import re
import time
from typing import TYPE_CHECKING

from .. import errors, paths, runtimes, store, util
from ..model import PERMISSION_MODES
from ..framework import exec as fw_exec
from . import activity, decisions, delivery, history, models, notify, others, policy, state, units

if TYPE_CHECKING:
    import argparse
    from ..context import Ctx


def _blocked(name, blocked, dry):
    if dry:
        return
    if blocked:
        doc = blocked.to_json()
        key = f"blocked:{name}:{blocked.fingerprint}"
        notify._clear(f"blocked:{name}:", keep=key)
        notify._emit("blocked", f"{name} needs you", blocked.text, unit=name,
                     fingerprint=blocked.fingerprint, data=doc)
    else:
        notify._clear(f"blocked:{name}:")



def _hook_unit(u, act=None, obs=None):
    st = state.get(u.name) or {}
    activity_name = act.activity if act else st.get("state", "unknown")
    since = act.since if act else st.get("updated")
    if activity_name == "idle" and st.get("idle_since") is not None:
        since = st["idle_since"]
    return {**u.to_json(), "id": u.id, "caps": u.caps.public(), "activity": activity_name,
            "since": since if since is not None else st.get("updated", u.started),
            "reason": act.reason if act else "", "ctx_tokens": obs.ctx_tokens if obs else st.get("ctx_tokens"),
            "last_message": obs.last_message if obs else st.get("last_message", ""),
            "result": store.read_json(paths.unit_dir(u.name) / "result.json", None)}

def _framework_checks(ctx, ready_units, all_units, actions, dry, views):
    fw = ctx.fw
    cache_path = paths.state_dir() / "framework" / "tick.json"
    cache = store.read_json(cache_path, {}) or {}
    now, sent = util.now(), set()
    for check in fw.ticks.checks:
        if not check.enabled or now - (cache.get("checks") or {}).get(check.id, 0) < check.every_minutes * 60:
            continue
        applies = check.applies_to if isinstance(check.applies_to, list) else [check.applies_to]
        candidates = [u for u in ready_units if u.auto and ("*" in applies or u.role in applies or u.tags.get("role") in applies)]
        if not candidates:
            continue
        if dry:
            actions.append({"step": "framework", "check": check.id, "result": "planned", "units": [u.name for u in candidates]})
            continue
        try:
            last = {u.name: (state.get(u.name) or {}).get("framework_sent_at", 0) for u in candidates}
            response = fw_exec.call(fw, check.exec, f"tick.check:{check.id}",
                                    {"units": [views[u.name] for u in candidates],
                                     "all": {"hosts": [{"id": ctx.host_id, "units": [views.get(u.name, _hook_unit(u)) for u in all_units]}]},
                                     "last_sent": last, "$host": {"id": ctx.host_id}}, timeout=60)
            proposed = response.get("actions") or []
            # Validate the whole response before performing any of its actions.
            for action in proposed:
                policy.forbid_forgery(action.get("text", ""))
            allowed = {u.name for u in candidates}
            for action in proposed:
                name, kind, text = action.get("unit"), action.get("kind", "send"), action.get("text", "")
                if name not in allowed:
                    continue
                if kind == "notify":
                    notify._emit("framework", check.id, text, unit=name,
                                 key=f"fw:{check.id}:{name}:{action.get('key') or notify._fingerprint('framework', text)}")
                    actions.append({"unit": name, "step": "framework", "check": check.id, "result": "notified"})
                elif kind == "send" and name not in sent and now - last[name] >= fw.ticks.min_gap_minutes * 60:
                    try:
                        prefix = time.strftime("%H:%M", time.localtime(now))
                        # ASSUMED(Replace leading hook stamps with the current core stamp.)
                        text = re.sub(r"^(?:\[airship-tick [0-2][0-9]:[0-5][0-9] [^\]\s]+\]\s*)+", "", text)
                        delivery.send(ctx, name, f"[airship-tick {prefix} {check.id}] {text}")
                        with store.locked(store.lock_path(paths.unit_state(name))):
                            if state.get(name):
                                state.update(name, framework_sent_at=now)
                        sent.add(name)
                        actions.append({"unit": name, "step": "framework", "check": check.id, "result": "sent"})
                    except errors.AirshipError as e:
                        actions.append({"unit": name, "step": "framework", "check": check.id, "result": "skipped", "detail": e.message})
            cache.setdefault("checks", {})[check.id] = now
            cache.setdefault("errors", {}).pop(check.id, None)
        except Exception as e:
            cache.setdefault("errors", {})[check.id] = {"id": check.id, "message": str(e), "ts": now}
            notify._emit("framework_error", f"Framework check {check.id} failed", str(e),
                         key=f"fwerr:{check.id}:{now // 86400}")
            actions.append({"step": "framework", "check": check.id, "result": "failed", "detail": str(e)})
        store.update_json(cache_path, lambda _: cache)
        status_path = paths.state_dir() / "framework" / "status.json"
        def record_errors(doc):
            doc.setdefault("result", {})["errors"] = list((cache.get("errors") or {}).values())
        store.update_json(status_path, record_errors)


def _status_collect(ctx, us, actions, views):
    fw = ctx.fw
    if not fw.status.exec:
        return
    path = paths.state_dir() / "framework" / "status.json"
    cached = store.read_json(path, {}) or {}
    if util.now() - cached.get("ts", 0) < fw.status.ttl_s:
        return
    try:
        result = fw_exec.call(fw, fw.status.exec, "status.collect", {"units": [views.get(u.name, _hook_unit(u)) for u in us]}, timeout=fw.status.timeout_s)
        def collected(doc):
            result["errors"] = doc.get("result", {}).get("errors", [])
            result.update(result.get("host") or {})
            return {"ts": util.now(), "result": result}
        store.update_json(path, collected)
        for u in us:
            extras = (result.get("units") or {}).get(u.name, {"chips": [], "data": {}})
            with store.locked(store.lock_path(paths.unit_state(u.name))):
                current = state.get(u.name) or {}
                if current and (current.get("started"), current.get("pane_pid")) == (u.started, u.pane_pid):
                    state.update(u.name, framework_status=extras)
    except Exception as e:
        util.log(f"status.collect: {e}")
        actions.append({"step": "status", "result": "failed", "detail": str(e)})



def _policy_pending(ctx, u, st, dry):
    """Reconcile pushed policy on a worker; explicit stricter unit modes stay stricter."""
    with store.locked(store.lock_path(paths.unit_state(u.name))):
        current = state.get(u.name) or {}
        if not current or any(current.get(k) != st.get(k) for k in ("launch_id", "started", "pane_pid")):
            return {}
        return _policy_pending_locked(ctx, u, current, dry)


def _policy_pending_locked(ctx, u, st, dry):
    pending = st.get("pending") or {}
    if u.in_place:
        return pending
    host_mode = ctx.host.mode
    old = st.get("host_permission") or u.permission
    desired = host_mode
    if st.get("permission_source") == "unit":
        desired = min((u.permission, host_mode), key=PERMISSION_MODES.index)
    if u.permission == desired or pending.get("permissions") == desired:
        return pending
    # A pushed document is configuration, not authorization to interrupt a unit.
    # Only an explicit policy/set command may queue an idle restart.
    chosen = "next-restart"
    # A default change applies only when the host changed, never to a deliberate unit request.
    if old == host_mode:
        return pending
    pending = {**pending, "permissions": desired, "apply": chosen}
    if not dry:
        state.update(u.name, pending=pending)
    return pending

def tick(ctx, fast: bool = False, dry: bool = False) -> list[dict]:
    # Nonblocking flock: a slow full tick must not accumulate fast invocations.
    path = paths.state_dir() / "tick.lock"
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return [{"step": "skip", "result": "locked"}]
        try:
            return _run(ctx, fast, dry)
        finally:
            fcntl.flock(lock, fcntl.LOCK_UN)


def _run(ctx, fast, dry):
    if not dry:
        delivery._reconcile_answers()
    poll = activity.Poll.take()
    poll.dry_run = dry
    us = units.list_units(poll=poll)
    actions, candidates, views = [], [], {}
    now = util.now()
    rows = {(r.socket, r.pane_id): r for r in poll.rows()}
    for u in us:
        try:
            with store.locked(store.lock_path(paths.unit_state(u.name))):
                st = state.get(u.name) or {}
                if not st or (st.get("started"), st.get("pane_pid")) != (u.started, u.pane_pid):
                    continue
                row = rows.get((u.socket, u.pane_id))
                if st.get("move") or row and row.tags.get("move"):
                    actions.append({"unit": u.name, "step": "skip", "result": "moving"})
                    continue
                if st.get("phase"):
                    actions.append({"unit": u.name, "step": "skip", "result": "refreshing"})
                    continue
                if not dry:
                    # Window observations repair derived limits, never request a refresh.
                    # A lower limit is enforced at the next ordinary Stop-hook check.
                    st = models._refresh_context(ctx, u.name)
                    u.ctx_limit = st.get("ctx_limit", u.ctx_limit)
                pv = poll.view(row) if row else None
                act, obs = activity.unit_activity(u, pv, st, [])
                if not dry:
                    activity._record_session(u, st, obs)
                views[u.name] = _hook_unit(u, act, obs)
                dead = row is None or row.pane_dead or act.activity in ("stopped", "done", "failed")
                if dead:
                    if not fast and u.caps.restart and u.auto and not u.in_place:
                        seen = st.get("exited_seen")
                        previous = [t for t in st.get("restart_times", []) if now - t < 6 * 3600]
                        if previous and (u.started or 0) > max(previous) and not st.get("restart_giveup"):
                            previous = []
                            if not dry:
                                state.update(u.name, restart_times=[])
                        maximum = notify._conf(ctx.cfg, "tick.max_restarts", 3)
                        grace = notify._conf(ctx.cfg, "tick.restart_after_minutes", 30) * 60
                        if len(previous) >= maximum or st.get("restart_giveup"):
                            result = "giveup"
                            if not dry:
                                state.update(u.name, restart_giveup=True)
                                notify.emit("restart_giveup", f"{u.name} restart limit reached", "Restart manually to resume automatic restarts", unit=u.name)
                        elif seen is None or now - seen < grace:
                            result = "waiting"
                            if not dry and seen is None:
                                state.update(u.name, exited_seen=now)
                                notify.emit("exited", f"{u.name} exited", "Waiting before restart", unit=u.name, fingerprint=str(u.started))
                        else:
                            result = "planned" if dry else "restarted"
                            if not dry:
                                # Release the state lock before restart waits on native hooks.
                                state.update(u.name, restart_times=previous + [now], exited_seen=None)
                        actions.append({"unit": u.name, "step": "restart", "result": result})
                    else:
                        result = "stopped"
                else:
                    result = "live"
                    if st.get("exited_seen") is not None and not dry:
                        state.update(u.name, exited_seen=None)
            if dead:
                if result == "restarted":
                    ctx._airship_restart_expected = {k: st.get(k) for k in ("name", "launch_id", "started", "pane_pid")}
                    try:
                        units.restart(ctx, u.name, message="Restarted by the airship tick after it exited.")
                    finally:
                        del ctx._airship_restart_expected
                    notify.emit("restarted", f"{u.name} restarted", "Resumed after exit", unit=u.name, fingerprint=str(now))
                continue
            pending = decisions.pending_answers(u.name)
            if pending:
                ids = [d.id for d in pending] if dry else delivery.deliver_answers(u.name, pending)
                actions.append({"unit": u.name, "step": "answers", "result": "planned" if dry else "sent" if ids else "queued", "ids": ids})
                if ids:
                    if not dry:
                        with decisions._lock():
                            for id in ids:
                                d = decisions.get(id)
                                d.delivered_via = "tick"
                                decisions._write(d)
                    continue
            if st.get("outbox"):
                count = len(st["outbox"]) if dry else delivery.flush_outbox(u.name)
                actions.append({"unit": u.name, "step": "outbox", "result": "planned" if dry else "sent", "count": count})
                if count:
                    continue
            why = delivery.ready(u, pv)
            pending_apply = _policy_pending(ctx, u, state.get(u.name) or st, dry)
            if fast and pending_apply.get("apply") == "idle" and not why and not u.in_place:
                if not dry:
                    ctx._airship_apply_expected = {**{k: st.get(k) for k in ("launch_id", "started", "pane_pid")},
                                                   "pending": pending_apply}
                    try:
                        units.restart(ctx, u.name)
                    except errors.AirshipError as exc:
                        if exc.code != "not_adoptable":
                            raise
                        actions.append({"unit": u.name, "step": "apply", "result": "restart needed", "detail": exc.message})
                        continue
                    finally:
                        del ctx._airship_apply_expected
                actions.append({"unit": u.name, "step": "apply", "result": "planned" if dry else "restarted"})
                continue
            if u.runtime and (u.in_place or not runtimes.get(u.runtime).caps.hooks):
                with store.locked(store.lock_path(paths.unit_state(u.name))):
                    current = state.get(u.name) or {}
                    if current and all(current.get(k) == st.get(k) for k in ("state", "launch_id", "pane_pid")):
                        _blocked(u.name, obs.blocked, dry)
                        if not dry:
                            state.update(u.name, blocked=obs.blocked.to_json() if obs.blocked else None)
            if not why:
                candidates.append(u)
        except Exception as e:
            util.log(f"tick {u.name}: {e}")
            actions.append({"unit": u.name, "step": "error", "result": "failed", "detail": str(e)})
    try:
        for other in others.other_rows(poll):
            blocked = other.get("blocked")
            if blocked:
                from ..model import Blocked
                blocked = Blocked.from_json(blocked)
            _blocked(other["id"], blocked, dry)
    except Exception as e:
        util.log(f"tick other panes: {e}")
    if not fast:
        _framework_checks(ctx, candidates, us, actions, dry, views)
        if not dry:
            for step, fn in (("sweep", lambda: history.sweep(us)), ("prune", lambda: decisions._prune(ctx.cfg)),
                             ("notify_prune", notify._prune)):
                try:
                    value = fn()
                    if value:
                        actions.append({"step": step, "result": "ok", "data": value})
                except Exception as e:
                    util.log(f"tick {step}: {e}")
            try:
                from ..moves import api
                actions.extend(api.on_tick(ctx))
            except Exception as e:
                util.log(f"tick move GC: {e}")
            _status_collect(ctx, us, actions, views)
    return actions


def cmd_tick(ctx: Ctx, a: argparse.Namespace) -> dict:
    actions = tick(ctx, a.fast, a.dry_run)
    result = dict(host=ctx.host_id, fast=a.fast, actions=actions)
    if actions == [{"step": "skip", "result": "locked"}]:
        result["skipped"] = "locked"
    return result
