"""Native runtime hooks, fenced by unit and session identity; errors only reach the log."""
from __future__ import annotations


import json
from typing import TYPE_CHECKING

from .. import paths, runtimes, store, util
from . import delivery, notify, policy, refresh, state, models

if TYPE_CHECKING:
    import argparse
    from ..context import Ctx


def handle(runtime: str, event: str, payload: dict) -> dict | None:
    try:
        name = policy._environment("AIRSHIP_UNIT")
        if not name or not isinstance(payload, dict):
            return None
        rt = runtimes.get(runtime)
        if not rt.caps.hooks:
            return None
        normalized, data = rt.normalize_hook(event, payload)
        aliases = {"SessionStart": "session_start", "UserPromptSubmit": "prompt_submit", "Stop": "stop",
                   "StopFailure": "stop_failure", "Notification": "notification", "PreCompact": "pre_compact", "SessionEnd": "session_end"}
        normalized = aliases.get(normalized, normalized)
        identity = policy.caller()
        if identity.managed and identity.unit and state.get(identity.unit):
            name = identity.unit
        elif not state.get(name):
            name = next((n for n in state.names() if name in (state.get(n) or {}).get("aliases", [])
                         and (state.get(n) or {}).get("session_id") == data.get("session_id")), name)
        with store.locked(store.lock_path(paths.unit_state(name))):
            st = state.get(name)
            if not st or st.get("runtime") != runtime or st.get("in_place"):
                return None
            launch_id = policy._environment("AIRSHIP_LAUNCH_ID")
            if launch_id and launch_id != st.get("launch_id"):
                return None
            sid = data.get("session_id")
            starting = st.get("state") == "starting" or st.get("activity") == "starting"
            clearing = normalized == "session_start" and data.get("source") == "clear" and st.get("phase") == "clearing"
            if not sid or sid != st.get("session_id") and not (normalized == "session_start" and (starting or clearing)):
                return None
            if st.get("move"):
                lease = st["move"]
                if normalized == "session_end" and lease.get("role") == "source":
                    state.update(name, state="frozen", frozen_at=util.now(), ended_at=util.now())
                elif normalized == "session_start" and lease.get("role") == "dest":
                    state.update(name, session_start_at=util.now_f(), session_id=sid,
                                 state="idle", source=data.get("source"),
                                 transcript=data.get("transcript") or data.get("transcript_path") or st.get("transcript"))
                elif st.get("state") != "frozen":
                    # A move waits for the turn to end, so turn state stays current; nothing else is triggered.
                    if normalized == "prompt_submit":
                        state.update(name, submitted_at=util.now_f(), state="working", idle_since=None)
                    elif normalized == "stop":
                        state.update(name, state="idle", idle_since=util.now())
                return None
            fields = {}
            transcript = data.get("transcript") or data.get("transcript_path")
            if transcript:
                fields["transcript"] = transcript
            if data.get("last_message") is not None:
                fields["last_message"] = data["last_message"]
            if starting:
                fields["session_id"] = sid
            if fields:
                state.update(name, **fields)
            result = None
            if normalized == "session_start":
                result = refresh.on_session_start(name, data)
            elif normalized == "stop":
                result = refresh.on_stop(name, data)
            elif normalized == "prompt_submit":
                state.update(name, state="working", notify_type="", submitted_at=util.now_f(),
                             submitted_prompt=data.get("prompt"), blocked=None, idle_since=None)
                delivery._reconcile_answers(name, prompt=data.get("prompt"))
                notify._clear(f"blocked:{name}:")
            elif normalized == "notification":
                kind = data.get("notify_type") or data.get("notification_type") or ""
                message = data.get("message") or ""
                state.update(name, state="idle" if kind in ("idle_prompt", "auth_success") else "waiting",
                             notify_type=kind, last=message)
                if kind not in ("idle_prompt", "auth_success"):
                    dialog_kind = "permission" if "permission" in kind else "question"
                    blocked = None
                    try:
                        u = delivery._unit(name)
                        _, pv = delivery._view(u)
                        observed = rt.blocked(pv, state.get(name) or {})
                        if observed:
                            blocked = {**observed.to_json(), "source": "hook"}
                    except Exception as e:
                        util.log(f"hook dialog observation {name}: {e}")
                    if not blocked:
                        fingerprint = notify._fingerprint(dialog_kind, message)
                        blocked = {"kind": dialog_kind, "text": message, "options": [], "fingerprint": fingerprint, "source": "hook", "since": util.now()}
                    state.update(name, blocked=blocked)
                    notify._clear(f"blocked:{name}:", keep=f"blocked:{name}:{blocked['fingerprint']}")
                    notify._emit("blocked", f"{name} needs you", blocked["text"], unit=name,
                                 fingerprint=blocked["fingerprint"], data=blocked)
                else:
                    state.update(name, blocked=None, idle_since=util.now())
                    notify._clear(f"blocked:{name}:")
            elif normalized == "stop_failure":
                error = data.get("last_error") or data.get("error") or data.get("message") or "Turn failed"
                state.update(name, state="idle", last_error=error)
                notify.emit("stop_failure", f"{name} turn failed", str(error), unit=name, fingerprint=str(util.now()))
            elif normalized == "pre_compact":
                state.update(name, pre_compact_at=util.now())
            elif normalized == "session_end" and data.get("reason") != "clear":
                state.update(name, state="stopped", ended_at=util.now())
            return rt.hook_response(event, result)
    except Exception as e:
        util.log(f"hook {runtime} {event}: {e}")
        return None


def cmd_hook(ctx: Ctx, a: argparse.Namespace) -> dict:
    try:
        raw = ctx.stdin.read()
        if a.event == "StatusLine":
            payload = raw.encode("utf-8") if isinstance(raw, str) else raw
            result = runtimes.get(a.runtime).statusline(payload, unit=policy._environment("AIRSHIP_UNIT"),
                launch_id=policy._environment("AIRSHIP_LAUNCH_ID"), command=getattr(a, "statusline_command", None))
            try:
                if unit := policy._environment("AIRSHIP_UNIT"):
                    models._refresh_context(ctx, unit)
            except Exception as e:
                util.log(f"statusline context: {e}")
            ctx.raw_output = result.out
            return {"stdout": result.out, "stderr": result.err, "exit_code": result.rc}
        payload = json.loads(raw or "{}")
        result = handle(a.runtime, a.event, payload)
        ctx.raw_output = json.dumps(result, ensure_ascii=False) + "\n" if result is not None else ""
    except Exception as e:
        util.log(f"hook payload: {e}")
        ctx.raw_output = ""
    return {"stdout": ctx.raw_output}
