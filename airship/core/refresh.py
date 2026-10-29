"""Handoff, clear, reinjection and resume with cooldown and move fencing."""
from __future__ import annotations


from pathlib import Path
from typing import TYPE_CHECKING

from .. import errors, paths, runtimes, store, util
from ..framework import loader, render
from ..framework.model import Framework
from . import decisions, delivery, notify, state, models

if TYPE_CHECKING:
    import argparse
    from ..context import Ctx

BUILTIN_REQUEST = ("Context refresh: this session is at {k}K tokens (limit {lim}K). Write your handoff to "
                   "{handoff_path} now (in-flight work, open PRs, blockers, open decision ids, next step), "
                   "then end your turn. airship clears context and resumes you from it within a minute; lanes keep running.")
BUILTIN_RESUME = "Context was refreshed by airship. Continue from your handoff."


def _framework():
    try:
        return loader.load(notify._load_cfg())
    except Exception as e:
        util.log(f"refresh framework: {e}")
        return Framework.none()


def _vars(name, st, fw):
    return {"unit": {**st, "name": name, "unit_dir": str(paths.unit_dir(name))},
            "k": (st.get("ctx_tokens") or 0) // 1000, "lim": (st.get("ctx_limit") or 0) // 1000,
            "host": {"id": st.get("host") or notify._self_id()}, "settings": fw.setting_values}


def _handoff(name, st, fw):
    return Path(render.render(fw.refresh.handoff_path, _vars(name, st, fw)))


def _text(name, st, fw, kind):
    file = getattr(fw.refresh, kind)
    if file:
        path = Path(file)
        if not path.is_absolute():
            path = Path(fw.path or ".") / path
        variables = _vars(name, st, fw)
        variables["unit"]["handoff_path"] = str(_handoff(name, st, fw))
        return render.render(path.read_text(encoding="utf-8"), variables)
    if kind == "resume":
        return BUILTIN_RESUME
    return BUILTIN_REQUEST.format(k=(st.get("ctx_tokens") or 0) // 1000,
                                  lim=(st.get("ctx_limit") or 0) // 1000,
                                  handoff_path=_handoff(name, st, fw))


def _answers(name, via):
    # The input claim and decision claim share the unit lock across hook and typed channels.
    with store.locked(store.lock_path(paths.unit_state(name))):
        st = state.get(name) or {}
        if st.get("move") or st.get("delivery_claim") and st["delivery_claim"].get("at", 0) > util.now_f() - 120:
            return []
        return decisions._claim(name, via)


def on_session_start(name: str, payload: dict) -> dict | None:
    fw = _framework()
    with store.locked(store.lock_path(paths.unit_state(name))):
        st = state.get(name) or {}
        if not st or st.get("move"):
            return None
        fields = {"state": "idle", "phase": "", "tries": 0, "refresh": False, "blocked": None,
                  "notify_type": "", "session_start_at": util.now_f(), "idle_since": util.now()}
        if payload.get("session_id"):
            fields["session_id"] = payload["session_id"]
        if payload.get("source") == "clear":
            fields.update(refresh=False, cleared_at=util.now(), clear_observed_at=util.now_f())
        st = state.update(name, **fields)
        parts = []
        enabled = fw.refresh.session_start
        if "identity" in enabled:
            parts.append(f"You are unit {name} on {st.get('host') or notify._self_id()}. AIRSHIP_UNIT={name}.")
        if "handoff" in enabled:
            path = _handoff(name, st, fw)
            if path.is_file():
                parts.append("=== Latest handoff ===\n" + path.read_text(encoding="utf-8"))
        if "units" in enabled:
            from . import units
            parts.append("=== Live units ===\n" + "\n".join(f"{u.name} ({u.runtime or u.kind})" for u in units.list_units()))
        if "decisions" in enabled:
            ds = [d for d in decisions.open_() if d.asker.get("unit") == name and d.status != "delivery_unknown"]
            if ds:
                parts.append("=== Your open decisions ===\n" + "\n".join(f"{d.id}: {d.question} [rec: {d.recommendation}]" for d in ds))
        if "answers" in enabled:
            ds = _answers(name, "hook_session_start")
            if ds:
                parts.append("=== Answers received while you were away ===\n" + "\n".join(decisions.answer_message(d) for d in ds))
        return {"additionalContext": "\n\n".join(parts)} if parts else None


def on_stop(name: str, payload: dict) -> dict | None:
    fw = _framework()
    spawn = False
    result = None
    with store.locked(store.lock_path(paths.unit_state(name))):
        st = models._refresh_context(None, name)
        if not st or st.get("move"):
            return None
        active = st.get("delivery_claim") or {}
        if active and active.get("at", 0) > util.now_f() - 120:
            state.update(name, state="idle", idle_since=util.now())
            return None
        answers = _answers(name, "hook_stop")
        if answers:
            state.update(name, state="working")
            return {"decision": "block", "reason": "Answers arrived while you were working:\n" + "\n".join(decisions.answer_message(d) for d in answers)}
        caps = st.get("caps") or {}
        if not caps.get("refresh") or not st.get("runtime"):
            state.update(name, state="idle", idle_since=util.now())
            return None
        rt = runtimes.get(st["runtime"])
        if rt.caps.refresh_mode != "handoff":
            state.update(name, state="idle", idle_since=util.now())
            return None
        tokens = rt.ctx_tokens(st.get("transcript"))
        if tokens is not None:
            st = state.update(name, ctx_tokens=tokens)
        now = util.now()
        phase = st.get("phase") or ""
        if phase == "handoff":
            handoff = _handoff(name, st, fw)
            if handoff.is_file() and handoff.stat().st_mtime >= st.get("handoff_at", 0):
                state.update(name, phase="clearing", state="idle", idle_since=util.now())
                spawn = True
            else:
                tries = st.get("tries", 0) + 1
                if tries <= fw.refresh.max_asks:
                    state.update(name, tries=tries, state="working")
                    result = {"decision": "block", "reason": _text(name, st, fw, "request")}
                else:
                    state.update(name, state="idle", phase="", tries=0, refresh=False,
                                 cooldown_until=now + fw.refresh.giveup_cooldown_s)
                    notify.emit("refresh_giveup", f"{name} refresh gave up", "No fresh handoff was written", unit=name, fingerprint=str(now))
        elif phase != "clearing":
            limit = st.get("ctx_limit")
            over = bool(limit and (st.get("ctx_tokens") or 0) >= limit and now >= st.get("cooldown_until", 0) and now - st.get("cleared_at", 0) > fw.refresh.cooldown_s)
            if over or st.get("refresh"):
                state.update(name, state="working", phase="handoff", handoff_at=now, tries=0)
                result = {"decision": "block", "reason": rt.refresh_text(_text(name, st, fw, "request"))}
            else:
                state.update(name, state="idle", idle_since=util.now())
    if spawn:
        util.spawn_detached([*paths.self_argv(), "_clear", name, "--json"], paths.log_file(f"clear-{name}.log"))
    return result


def request(ctx, name: str, queue: bool = False) -> dict:
    from . import units
    u = units._lookup(ctx, name)
    if not u.caps.refresh or not u.runtime:
        raise errors.refused("unit has no refresh capability", "no_refresh_cap")
    st = state.get(name) or {}
    if st.get("move"):
        raise errors.not_ready("unit is moving", "unit_moving")
    rt = runtimes.get(u.runtime)
    fw = ctx.fw
    if ctx.dry_run:
        return {"unit": u.id, "result": "requested", "mode": rt.caps.refresh_mode,
                "phase": st.get("phase") or ""}
    if rt.caps.refresh_mode == "compact":
        return delivery.send(ctx, name, rt.refresh_text(""), queue)
    with store.locked(store.lock_path(paths.unit_state(name))):
        st = state.get(name) or {}
        if st.get("move"):
            raise errors.not_ready("unit is moving", "unit_moving")
        if st.get("phase"):
            return {"unit": u.id, "result": "requested"}
        state.update(name, refresh=True)
    claimed = None
    try:
        claimed = delivery.claim(name)
        # Reserve the handoff phase before the prompt can trigger a fast Stop hook.
        with store.locked(store.lock_path(paths.unit_state(name))):
            _, pv = delivery._view(u)
            why = delivery.ready(u, pv)
            if why:
                raise errors.not_ready(why, delivery._REASONS.get(why, "busy"))
            st = state.update(name, phase="handoff", handoff_at=util.now(), tries=0)
        delivery._emit(u, rt.refresh_text(_text(name, st, fw, "request")), claimed, internal=True)
        return {"unit": u.id, "result": "sent"}
    except errors.AirshipError as e:
        if e.kind != "not_ready":
            raise
        if e.code == "not_submitted":
            state.update(name, phase="")
        return {"unit": u.id, "result": "requested", "reason": e.message}
    finally:
        if claimed:
            delivery._release(name, claimed)



def busy(name: str) -> str:
    fw = _framework()
    probe = fw.refresh.busy_probe
    if not probe:
        return ""
    from ..framework import exec as fw_exec
    try:
        u = delivery._unit(name)
        _, pv = delivery._view(u)
        result = fw_exec.call(fw, probe["exec"], "refresh.busy", {"unit": u.to_json(), "process_tree": pv.procs}, timeout=probe.get("timeout_s", 10))
        return result.get("reason") or "busy" if result.get("busy") else ""
    except Exception as e:
        util.log(f"refresh busy probe {name}: {e}")
        return "busy probe failed"


def _giveup(name, fw, reason, cooldown=None, *, cycle=None):
    with store.locked(store.lock_path(paths.unit_state(name))):
        st = state.get(name) or {}
        if not st or cycle is not None and any(st.get(k) != v for k, v in cycle.items()):
            return {"unit": name, "result": "skipped"}
        if st.get("move"):
            return {"unit": name, "result": "skipped", "reason": "moving"}
        state.update(name, phase="", refresh=False, cooldown_until=util.now() + (cooldown or fw.refresh.giveup_cooldown_s))
    notify.emit("refresh_giveup", f"{name} refresh gave up", reason, unit=name, fingerprint=str(util.now()))
    return {"unit": name, "result": "gave_up", "reason": reason}


def clear_watch(name: str) -> dict:
    fw = _framework()
    # Separate watcher lock makes duplicate helper invocations idempotent without blocking hooks.
    with store.locked(paths.unit_dir(name) / "clear.lock"):
        st = state.get(name) or {}
        if st.get("phase") != "clearing":
            return {"unit": name, "result": "skipped"}
        cycle = {k: st.get(k) for k in ("started", "handoff_at")}
        def current():
            with store.locked(store.lock_path(paths.unit_state(name))):
                fresh = state.get(name) or {}
                if not fresh or any(fresh.get(k) != v for k, v in cycle.items()):
                    return {}
                if fresh.get("move"):
                    state.update(name, phase="", refresh=False)
                return fresh
        end = util.monotonic() + fw.refresh.clear_timeout_s
        while util.monotonic() < end:
            st = current()
            if st.get("move"):
                return {"unit": name, "result": "skipped", "reason": "moving"}
            if st.get("phase") != "clearing":
                return {"unit": name, "result": "skipped"}
            if not busy(name):
                try:
                    clear_at = util.now_f()
                    u = delivery._unit(name)
                    delivery._send_internal(name, runtimes.get(u.runtime).clear_text(),
                                            expected={**cycle, "phase": "clearing"})
                    break
                except errors.AirshipError as e:
                    observed = state.get(name) or {}
                    if e.code == "not_submitted" and observed.get("clear_observed_at", 0) >= clear_at:
                        break
                    if e.kind != "not_ready":
                        raise
            util.sleep(3)
        else:
            return _giveup(name, fw, "clear watcher timed out", cycle={**cycle, "phase": "clearing"})
        end = util.monotonic() + 30
        while util.monotonic() < end:
            st = current()
            if not st:
                return {"unit": name, "result": "skipped"}
            if st.get("move"):
                return {"unit": name, "result": "skipped", "reason": "moving"}
            if st.get("phase") == "" and st.get("clear_observed_at", 0) >= clear_at:
                break
            util.sleep(1)
        else:
            return _giveup(name, fw, "clear was not observed", fw.refresh.cooldown_s,
                           cycle={**cycle, "phase": "clearing"})
        with store.locked(store.lock_path(paths.unit_state(name))):
            st = current()
            if not st or st.get("move") or st.get("phase"):
                return {"unit": name, "result": "skipped"}
            state.update(name, refresh=False, cleared_at=util.now())
        # Resume has the ordinary gate; queue it when another hook has started a turn.
        from ..context import Ctx
        result = delivery._send(Ctx(), name, _text(name, st, fw, "resume"), queue=True,
                                expected={**cycle, "phase": ""})
        notify.emit("refreshed", f"{name} refreshed", "Context cleared and resume delivered", unit=name, fingerprint=str(util.now()))
        return {"unit": name, "result": "refreshed", "resume": result["result"]}


def cmd_refresh(ctx: Ctx, a: argparse.Namespace) -> dict:
    result = request(ctx, a.target, a.queue)
    u = delivery._unit(a.target)
    return {**result, "mode": runtimes.get(u.runtime).caps.refresh_mode,
            "phase": (state.get(u.name) or {}).get("phase") or ""}


def cmd__clear(ctx: Ctx, a: argparse.Namespace) -> dict:
    return clear_watch(a.unit)
