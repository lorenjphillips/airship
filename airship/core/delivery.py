"""Input gate, claims, outbox and verified verbatim delivery."""
from __future__ import annotations


import secrets
from typing import TYPE_CHECKING

from .. import errors, paths, runtimes, store, util
from ..model import PaneView, Unit
from . import decisions, policy, state

if TYPE_CHECKING:
    import argparse
    from ..context import Ctx

OUTBOX_MAX = 20
_REASONS = {"not running": "not_running", "moving": "unit_moving", "refreshing": "refreshing",
            "dialog open": "dialog_open", "busy": "busy", "draft in input": "draft_in_input",
            "starting": "starting"}


class _AdoptedServer:
    def __init__(self, foreign, pane):
        from ..host.tmux import AdoptedPane
        self.foreign, self.pane = foreign, pane
        self.handle = AdoptedPane(foreign, pane)

    def send_text(self, pane, text, **kw):
        if pane != self.pane:
            raise errors.refused("pane is not adopted", "not_managed")
        self.handle.send_text(text, **kw)

    def send_key(self, pane, *keys):
        if pane != self.pane:
            raise errors.refused("pane is not adopted", "not_managed")
        self.handle.send_key(*keys)

    def capture(self, pane, **kw):
        return self.foreign.capture(pane, **kw)


def _unit(name):
    from . import units
    return units.find(name)


def _view(u):
    from ..host import tmux, procs
    server = tmux.managed()
    if u.in_place:
        foreign = tmux.ForeignServer(u.server, u.socket)
        server = _AdoptedServer(foreign, u.pane_id)
        row = foreign.pane(u.pane_id)
    else:
        row = server.pane(u.pane_id) if u.pane_id else None
    if row is None or row.pane_pid != u.pane_pid:
        raise errors.not_ready("unit is not running", "not_running")
    table = procs.proc_table()
    pv = PaneView(row=row, procs=procs.proc_tree(row.pane_pid, table) if row.pane_pid else [],
                  capture=server.capture)
    return server, pv


def _gate(u, pv, st, *, internal=False):
    if pv.row.pane_dead or not u.runtime:
        return "not running"
    rt = runtimes.get(u.runtime)
    adapter_state = {**st, "phase": ""} if internal else st
    if internal:
        adapter_state["refresh"] = False
    obs = rt.observe(pv, adapter_state, {})
    reason = rt.ready_for_input(pv, adapter_state, obs)
    if obs.activity in ("stopped", "done", "failed") or reason in ("not running", "not_running"):
        return "not running"
    if st.get("move") or pv.row.tags.get("move"):
        return "moving"
    if st.get("phase") and not internal:
        return "refreshing"
    if rt.blocked(pv, adapter_state) or obs.blocked:
        return "dialog open"
    aliases = {"not_running": "not running", "draft_in_input": "draft in input",
               "dialog_open": "dialog open", "working": "busy", "unknown": "starting"}
    return aliases.get(reason, reason)


def ready(u: Unit, pv: PaneView) -> str:
    return _gate(u, pv, state.get(u.name) or {})


def _claim(unit: str, move_id: str | None = None) -> dict:
    token = secrets.token_hex(12)
    with store.locked(store.lock_path(paths.unit_state(unit))):
        st = state.get(unit)
        if not st:
            raise errors.not_found(f"no unit {unit}", "unit_not_found")
        lease = st.get("move") or {}
        if lease and not (move_id and lease.get("move_id") == move_id and lease.get("role") == "dest"):
            raise errors.not_ready("unit is moving", "unit_moving")
        existing = st.get("delivery_claim") or {}
        if existing and util.now_f() - existing.get("at", 0) < 120:
            raise errors.not_ready("another delivery is in progress", "busy")
        result = {"token": token, "at": util.now_f(), "decisions": []}
        state.update(unit, delivery_claim={"token": token, "at": result["at"]})
        return result


def claim(unit: str) -> dict:
    return _claim(unit)


def _release(unit, claimed):
    def drop(st):
        if (st.get("delivery_claim") or {}).get("token") == claimed["token"]:
            st.pop("delivery_claim", None)
    with store.locked(store.lock_path(paths.unit_state(unit))):
        if state.get(unit):
            state.mutate(unit, drop)


def revert(unit: str, claim: dict) -> None:
    decisions._revert(claim.get("decisions", []))
    _release(unit, claim)


def _emit(u, text, claimed, *, internal=False, draft=False):
    # Do not hold the state lock during submit confirmation: hooks write submitted_at.
    with store.locked(store.lock_path(paths.unit_state(u.name))):
        st = state.get(u.name) or {}
        if not st:
            raise errors.not_found(f"no unit {u.name}", "unit_not_found")
        if (st.get("delivery_claim") or {}).get("token") != claimed["token"]:
            raise errors.not_ready("input claim expired", "busy")
        if (st.get("socket"), st.get("pane_id"), st.get("pane_pid")) != (u.socket, u.pane_id, u.pane_pid):
            raise errors.not_ready("unit pane changed", "not_running")
        if any(st.get(k) != v for k, v in claimed.get("expected", {}).items()):
            raise errors.not_ready("refresh cycle changed", "refreshing")
        server, pv = _view(u)
        why = _gate(u, pv, st, internal=internal)
        if why:
            raise errors.not_ready(why, _REASONS.get(why, "busy"))
        rt = runtimes.get(u.runtime)
        t0 = util.now_f()
    # The claim fences lifecycle changes while native hooks acquire the state lock.
    if draft:
        server.send_text(u.pane_id, text, paste=True, enter=False)
        return
    rt.send(server, u.pane_id, text)
    def submitted():
        end = util.monotonic() + 5
        while True:
            if rt.submitted(server, u.pane_id, state.get(u.name) or {}, t0):
                return True
            if util.monotonic() >= end:
                return False
            util.sleep(min(0.1, end - util.monotonic()))
    if not submitted():
        server.send_key(u.pane_id, "Enter")
        if not submitted():
            raise errors.not_ready("submit was not confirmed", "not_submitted")


def _send_internal(name, text, *, expected=None):
    u = _unit(name)
    claimed = claim(name)
    claimed["expected"] = expected or {}
    try:
        _emit(u, text, claimed, internal=True)
    finally:
        _release(name, claimed)


def send(ctx, name: str, text: str, queue: bool = False, *, draft: bool = False) -> dict:
    return _send(ctx, name, text, queue, draft=draft)


def _send(ctx, name, text, queue=False, *, expected=None, draft=False):
    if draft and queue:
        raise errors.usage('--draft cannot be combined with --queue', 'bad_args')
    if not (text or "").strip():
        raise errors.usage("message is empty", "bad_args", hint="pass --text, --file or --stdin with content")
    policy.forbid_forgery(text)
    if ctx.dry_run:
        from . import units
        u = units._lookup(ctx, name)
        why = ready(u, _view(u)[1])
        if why and (not queue or why == "moving"):
            raise errors.not_ready(why, _REASONS.get(why, "busy"))
        if why and len((state.get(name) or {}).get("outbox") or []) >= OUTBOX_MAX:
            raise errors.refused("outbox is full", "outbox_full")
        return {"unit": u.id, "result": "queued" if why else "drafted" if draft else "sent", **({"reason": why} if why else {})}
    u = _unit(name)
    claimed = None
    try:
        claimed = claim(name)
        claimed["expected"] = expected or {}
        if draft:
            _emit(u, text, claimed, draft=True)
        else:
            _emit(u, text, claimed)
        return {"unit": u.id, "result": "drafted" if draft else "sent"}
    except errors.AirshipError as e:
        if not queue or e.kind != "not_ready" or e.code in ("not_submitted", "unit_moving"):
            raise
        def enqueue(st):
            if not st:
                raise errors.not_found(f"no unit {name}", "unit_not_found")
            if st.get("move"):
                raise errors.not_ready("unit is moving", "unit_moving")
            if any(st.get(k) != v for k, v in (expected or {}).items()):
                raise errors.not_ready("refresh cycle changed", "refreshing")
            outbox = st.setdefault("outbox", [])
            if len(outbox) >= OUTBOX_MAX:
                raise errors.refused("outbox is full", "outbox_full")
            outbox.append({"id": secrets.token_hex(8), "text": text, "created": util.now()})
        state.mutate(name, enqueue)
        return {"unit": u.id, "result": "queued", "reason": e.message}
    finally:
        if claimed:
            _release(name, claimed)


def deliver_answers(name: str, ds: list) -> list[str]:
    if not ds:
        return []
    claimed = None
    try:
        u = _unit(name)
        claimed = claim(name)
        # Claim from disk, never trust stale copies supplied by another delivery channel.
        claimed["decisions"] = decisions._claim(name, "send", {d.id for d in ds})
        if not claimed["decisions"]:
            return []
        _emit(u, "\n".join(decisions.answer_message(d) for d in claimed["decisions"]), claimed)
        return [d.id for d in claimed["decisions"]]
    except errors.AirshipError as e:
        if claimed:
            revert(name, claimed)
        util.log(f"answer delivery {name}: {e.code}")
        return []
    except Exception:
        if claimed:
            revert(name, claimed)
        raise
    finally:
        if claimed:
            _release(name, claimed)


def flush_outbox(name: str) -> int:
    count = 0
    while True:
        # Answers take priority even when they arrive during a long outbox flush.
        if decisions.pending_answers(name):
            return count
        claimed = None
        try:
            u = _unit(name)
            claimed = claim(name)
            outbox = (state.get(name) or {}).get("outbox") or []
            if not outbox:
                return count
            entry = outbox[0]
            text = entry["text"] if isinstance(entry, dict) else entry
            policy.forbid_forgery(text)
            _emit(u, text, claimed)
            def dequeue(st):
                current = st.get("outbox") or []
                if current and current[0] == entry:
                    st["outbox"] = current[1:]
            state.mutate(name, dequeue)
            count += 1
        except errors.AirshipError as e:
            util.log(f"outbox {name}: {e.code}")
            return count
        finally:
            if claimed:
                _release(name, claimed)


def cmd_send(ctx: Ctx, a: argparse.Namespace) -> dict:
    text = a.text
    try:
        if a.stdin or a.file == "-":
            text = ctx.stdin.read()
            if isinstance(text, bytes):
                text = text.decode("utf-8")
        elif a.file:
            from pathlib import Path
            text = Path(a.file).read_text(encoding="utf-8")
    except (OSError, UnicodeError) as e:
        raise errors.usage(f"cannot read message: {e}", "invalid_value") from e
    return send(ctx, a.target, text, a.queue, draft=True) if getattr(a, 'draft', False) else send(ctx, a.target, text, a.queue)


def cmd_dialog(ctx: Ctx, a: argparse.Namespace) -> dict:
    from . import activity, notify
    if a.choose is None:
        try:
            u = _unit(a.target)
            _, pv = _view(u)
            blocked = runtimes.get(u.runtime).blocked(pv, state.get(u.name) or {}) if u.runtime else None
        except errors.AirshipError as e:
            if e.code not in ("not_managed", "unit_not_found"):
                raise
            poll = activity.Poll.take()
            row = next((r for r in poll.rows() if f"{r.server}:{r.pane_id}" == a.target), None)
            if row is None:
                raise errors.not_found("no pane", "pane_not_found")
            pv = poll.view(row)
            _, obs = activity.pane_activity(pv)
            blocked = obs.blocked
        return {"blocked": blocked.to_json() if blocked else None,
                "screen_tail": pv.screen()[-4000:] if blocked else None}
    policy.require_operator(ctx, a.operator)
    claimed = None
    try:
        if ctx.dry_run:
            from . import units
            u = units._lookup(ctx, a.target)
        else:
            u = _unit(a.target)
        with store.locked(store.lock_path(paths.unit_state(u.name))):
            if not ctx.dry_run:
                claimed = claim(u.name)
            server, pv = _view(u)
            st = state.get(u.name) or {}
            if st.get("move"):
                raise errors.not_ready("unit is moving", "unit_moving")
            rt = runtimes.get(u.runtime) if u.runtime else None
            blocked = rt.blocked(pv, st) if rt else None
            if not blocked or blocked.fingerprint != a.fingerprint:
                raise errors.not_ready("dialog changed", "dialog_changed")
            if not 1 <= a.choose <= len(blocked.options):
                raise errors.usage("option index is out of range")
            if ctx.dry_run:
                return {"unit": u.id, "result": "chosen"}
            server.send_text(u.pane_id, str(a.choose), paste=False, enter=False)
        end = util.monotonic() + 3
        while util.monotonic() < end:
            _, fresh = _view(u)
            current = rt.blocked(fresh, state.get(u.name) or {})
            if not current or current.fingerprint != blocked.fingerprint:
                notify._clear(f"blocked:{u.name}:")
                policy.audit(ctx, "dialog", {"unit": u.name, "choose": a.choose}, "ok")
                return {"unit": u.id, "result": "chosen"}
            util.sleep(0.1)
        raise errors.internal("dialog remains open", details={"screen": fresh.screen().splitlines()[-1:]})
    except errors.AirshipError as e:
        policy.audit(ctx, "dialog", {"target": a.target, "choose": a.choose}, e.code)
        raise
    finally:
        if claimed:
            _release(u.name, claimed)
