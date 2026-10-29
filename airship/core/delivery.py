"""Input gate, claims, outbox and verified verbatim delivery."""
from __future__ import annotations


import secrets
import hashlib
import time
from pathlib import Path
from typing import TYPE_CHECKING

from .. import errors, paths, runtimes, store, util
from ..model import PaneView, Unit
from . import attachments as attachment_service, decisions, policy, state

if TYPE_CHECKING:
    import argparse
    from ..context import Ctx

OUTBOX_MAX = 20
_ANSWER_GRACE = 10
_ATTEMPT_IDENTITY = ("runtime", "socket", "pane_id", "pane_pid", "started", "launch_id", "session_id")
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
    decisions._revert(claim.get("decisions", []), input_attempted=claim.get("input_attempted", False),
                      error=claim.get("error"))
    _release(unit, claim)


def _record_answer_attempt(u, st, text, claimed, t0):
    attempt = {"at": t0, "token": claimed["token"], "text": text,
               "identity": {k: st.get(k) for k in _ATTEMPT_IDENTITY},
               "received": st.get("received", 0)}
    rt = runtimes.get(u.runtime)
    path = rt.transcript(u.session_id, u.dir) if u.session_id else None
    if path:
        attempt["transcript"] = path
        try:
            stat = Path(path).stat()
            attempt.update(offset=stat.st_size, file_id=[stat.st_dev, stat.st_ino])
        except OSError:
            pass
    with decisions._lock():
        for old in claimed["decisions"]:
            d = decisions.get(old.id)
            if d.status == "delivery_unknown":
                d.delivery_attempt = attempt
                decisions._write(d)
    claimed["answer_attempt"] = attempt


def _answer_transcript_receipt(rt, st, attempt):
    """Only native user events, parsed by the adapter, can confirm exact text."""
    from ..runtimes.transcript import scan_records
    sid = attempt["identity"].get("session_id")
    if not sid:
        return False
    path = attempt.get("transcript") or rt.transcript(sid, st.get("dir", ""))
    if not path or path.endswith(".zst"):
        return False
    try:
        stat = Path(path).stat()
        identity = [stat.st_dev, stat.st_ino]
        offset = attempt.get("offset", 0) if attempt.get("file_id") == identity else 0
        if stat.st_size < offset:
            offset = 0
        attempt.update(transcript=path, file_id=identity, offset=offset)
        parser = rt.transcript_parser(sid)
        for begin, end, record in scan_records(path, offset, deadline=time.monotonic() + .1):
            attempt["offset"] = end
            if record:
                for event in parser.feed(record, begin):
                    if (event.get("kind") == "user" and event.get("text") == attempt["text"]
                            and event.get("ts", 0) >= attempt["at"] - 1):
                        return True
    except (OSError, ValueError, TypeError, KeyError):
        pass
    return False


def _reconcile_answers(name=None, *, prompt=None):
    """Observe fenced attempts without claiming input or emitting any keys."""
    ds = [d for d in decisions._all() if d.status == "delivery_unknown" and d.delivery_attempt
          and (name is None or d.asker.get("unit") == name)]
    confirmed = []
    # A batch has one native receipt and one saved attempt, even for several answers.
    batches = {}
    for d in ds:
        batches.setdefault((d.asker["unit"], d.delivery_attempt["token"]), []).append(d)
    for (unit, token), batch in batches.items():
        with store.locked(store.lock_path(paths.unit_state(unit))):
            st = state.get(unit) or {}
            attempt = dict(batch[0].delivery_attempt)
            if not st or any(st.get(k) != v for k, v in attempt["identity"].items()):
                continue
            rt = runtimes.get(st["runtime"])
            received = prompt == attempt["text"] if prompt is not None else False
            if not received and prompt is None and (st.get("input_attempt") or {}).get("token") == token:
                # Later native sends replace this token. An unrelated hook prompt
                # cannot lend its timestamp to an older uncertain answer.
                hook_matches = (st.get("submitted_at", 0) < attempt["at"] or
                                st.get("submitted_prompt") in (None, attempt["text"]))
                if hook_matches:
                    try:
                        u = _unit(unit)
                        server, _ = _view(u)
                        received = rt.submitted(server, u.pane_id, {**st, "received": attempt["received"]}, attempt["at"])
                    except (errors.AirshipError, OSError):
                        pass
            received = received or _answer_transcript_receipt(rt, st, attempt)
            with decisions._lock():
                current = [decisions.get(d.id) for d in batch]
                current = [d for d in current if d.status == "delivery_unknown" and
                           (d.delivery_attempt or {}).get("token") == token]
                if received:
                    decisions._confirm(current)
                    confirmed.extend(d.id for d in current)
                else:
                    for d in current:
                        d.delivery_attempt = attempt
                        decisions._write(d)
    return confirmed


def _await_answer_confirmation(name, claimed):
    attempt = claimed.get("answer_attempt")
    if not attempt:
        return []
    end = util.monotonic() + max(0, attempt["at"] + _ANSWER_GRACE - util.now_f())
    while True:
        _reconcile_answers(name)
        ids = [d.id for d in claimed["decisions"] if decisions.get(d.id).delivered]
        if len(ids) == len(claimed["decisions"]) or util.monotonic() >= end:
            return ids
        util.sleep(min(.1, end - util.monotonic()))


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
        # Consume any late acknowledgement before a new input supersedes its
        # adapter signal. Exact transcript receipts remain eligible afterwards.
        _reconcile_answers(u.name)
        outbox = st.get("outbox") or []
        if not internal and not claimed.get("decisions") and decisions.pending_answers(u.name):
            raise errors.not_ready("pending answers take priority", "busy")
        if outbox and not internal and not claimed.get("decisions") and claimed.get("queue_id") != _queue_entry(outbox[0], 0)["id"]:
            raise errors.not_ready("queued messages take priority", "busy")
        rt = runtimes.get(u.runtime)
        items = claimed.get('attachments') or []
        if items:
            items = attachment_service._validated(u.runtime, items, snapshot=True)
            native = attachment_service._text(u.runtime, text, items)
            policy.forbid_forgery(native)
            if not draft:
                receipt = {'session_id': u.session_id, 'text': text, 'native_text': native,
                           'attachments': items, 'created': util.now(), 'pane_pid': st.get('pane_pid'), 'started': st.get('started')}
                state.update(u.name, attachment_receipts=((st.get('attachment_receipts') or []) + [receipt])[-200:])
            text = native
        t0 = util.now_f()
        if not draft:
            if claimed.get("decisions"):
                _record_answer_attempt(u, st, text, claimed, t0)
            state.update(u.name, input_attempt={"token": claimed["token"], "at": t0})
    # The claim fences lifecycle changes while native hooks acquire the state lock.
    if draft:
        server.send_text(u.pane_id, text, paste=True, enter=False)
        return
    claimed["input_attempted"] = True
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
        raise errors.not_ready("submit was not confirmed", "not_submitted")


def _send_internal(name, text, *, expected=None):
    u = _unit(name)
    claimed = claim(name)
    claimed["expected"] = expected or {}
    try:
        _emit(u, text, claimed, internal=True)
    finally:
        _release(name, claimed)


def send(ctx, name: str, text: str, queue: bool = False, *, draft: bool = False, attachments: list[dict] | None = None) -> dict:
    return _send(ctx, name, text, queue, draft=draft, attachments=attachments)


def _send(ctx, name, text, queue=False, *, expected=None, draft=False, attachments=None):
    attachments = attachments or []
    if draft and queue:
        raise errors.usage('--draft cannot be combined with --queue', 'bad_args')
    if not (text or "").strip() and not attachments:
        raise errors.usage("message is empty", "bad_args", hint="pass --text, --file or --stdin with content")
    policy.forbid_forgery(text or '')
    text = text or ''
    if attachments:
        u = _unit(name)
        if ctx.dry_run:
            attachment_service._batch(attachments)
            attachment_service._support(u.runtime, attachments)
        else:
            attachments = attachment_service._validated(u.runtime, attachments)
    extra = {'attachments': attachments} if attachments else {}
    if ctx.dry_run:
        from . import units
        u = units._lookup(ctx, name)
        why = ready(u, _view(u)[1])
        if not why and ((state.get(name) or {}).get("outbox") or decisions.pending_answers(name)):
            why = "busy"
        if why and (not queue or why == "moving"):
            raise errors.not_ready(why, _REASONS.get(why, "busy"))
        if why and len((state.get(name) or {}).get("outbox") or []) >= OUTBOX_MAX:
            raise errors.refused("outbox is full", "outbox_full")
        return {"unit": u.id, **extra, "result": "queued" if why else "drafted" if draft else "sent", **({"reason": why} if why else {})}
    u = _unit(name)
    claimed = None
    try:
        # Yield before taking an input claim. Otherwise a sustained producer can
        # hold the claim through gate checks and enqueue, starving answer delivery
        # even though it cannot overtake the existing queue head.
        with store.locked(store.lock_path(paths.unit_state(name))):
            st = state.get(name) or {}
            if st.get("move"):
                raise errors.not_ready("unit is moving", "unit_moving")
            if decisions.pending_answers(name):
                raise errors.not_ready("pending answers take priority", "busy")
            if st.get("outbox"):
                raise errors.not_ready("queued messages take priority", "busy")
            claimed = claim(name)
        claimed["expected"] = expected or {}
        claimed["attachments"] = attachments
        if draft:
            _emit(u, text, claimed, draft=True)
        else:
            _emit(u, text, claimed)
        return {"unit": u.id, **extra, "result": "drafted" if draft else "sent"}
    except errors.AirshipError as e:
        if not queue or e.kind != "not_ready" or e.code in ("not_submitted", "unit_moving") or (claimed or {}).get("input_attempted"):
            raise
        queued = {}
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
            entry = {"id": secrets.token_hex(8), "text": text, "created": util.now(), "status": "pending", **extra}
            outbox.append(entry)
            st["queue_revision"] = st.get("queue_revision", 0) + 1
            queued.update(entry)
        state.mutate(name, enqueue)
        return {"unit": u.id, **extra, "result": "queued", "reason": e.message, "message_id": queued["id"], "status": "pending",
                "revision": (state.get(name) or {}).get("queue_revision", 0)}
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
        decisions._confirm(claimed["decisions"])
        return [d.id for d in claimed["decisions"]]
    except errors.AirshipError as e:
        if claimed:
            claimed["error"] = e.to_json()
            decisions._revert(claimed.get("decisions", []), input_attempted=claimed.get("input_attempted", False),
                              error=claimed["error"])
            if claimed.get("input_attempted"):
                return _await_answer_confirmation(name, claimed)
        util.log(f"answer delivery {name}: {e.code}: {e.message}")
        return []
    except Exception as e:
        if claimed:
            claimed["error"] = errors.internal("native answer delivery failed").to_json()
            decisions._revert(claimed.get("decisions", []), input_attempted=claimed.get("input_attempted", False),
                              error=claimed["error"])
            if claimed.get("input_attempted"):
                util.log(f"answer delivery {name}: {type(e).__name__}")
                return _await_answer_confirmation(name, claimed)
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
        entry = None
        try:
            u = _unit(name)
            claimed = claim(name)
            with store.locked(store.lock_path(paths.unit_state(name))):
                st = state.get(name) or {}
                outbox = st.get("outbox") or []
                if not outbox:
                    return count
                entry = _queue_entry(outbox[0], 0)
                entry.pop("error", None)
                # A crashed or unconfirmed submission must never be submitted twice.
                if entry["status"] != "pending":
                    return count
                def take(st):
                    st["outbox"][0] = {**entry, "status": "delivering"}
                    st["queue_revision"] = st.get("queue_revision", 0) + 1
                state.mutate(name, take)
            claimed["queue_id"] = entry["id"]
            claimed["attachments"] = entry.get("attachments") or []
            policy.forbid_forgery(entry["text"])
            _emit(u, entry["text"], claimed)
            def dequeue(st):
                current = st.get("outbox") or []
                if current and current[0].get("id") == entry["id"]:
                    st["outbox"] = current[1:]
                    st["queue_delivered"] = (st.get("queue_delivered", []) + [
                        {**entry, "status": "delivered", "delivered_at": util.now(), "session_id": u.session_id}])[-OUTBOX_MAX:]
                    st["queue_revision"] = st.get("queue_revision", 0) + 1
            state.mutate(name, dequeue)
            count += 1
        except errors.AirshipError as e:
            if entry:
                def restore(st):
                    for item in st.get("outbox") or []:
                        if isinstance(item, dict) and item.get("id") == entry["id"]:
                            item["status"] = "delivery_unknown" if (claimed or {}).get("input_attempted") or e.code == "not_submitted" else "pending"
                            item["error"] = e.to_json()
                            st["queue_revision"] = st.get("queue_revision", 0) + 1
                state.mutate(name, restore)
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
    import json
    try:
        items = [json.loads(raw) for raw in (getattr(a, 'attachment', None) or [])]
        attachment_service._batch(items)
    except (ValueError, TypeError, KeyError):
        raise errors.usage('Invalid attachment descriptor JSON', 'invalid_value') from None
    return send(ctx, a.target, text, a.queue, draft=bool(getattr(a, 'draft', False)), attachments=items)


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
        if not ctx.dry_run:
            claimed = claim(u.name)
        end = util.monotonic() + 3
        entered = False
        previous_frame = None
        while True:
            with store.locked(store.lock_path(paths.unit_state(u.name))):
                st = state.get(u.name) or {}
                if (st.get("socket"), st.get("pane_id"), st.get("pane_pid"), st.get("started")) != (u.socket, u.pane_id, u.pane_pid, u.started):
                    raise errors.not_ready("unit pane changed", "not_running")
                identity = [u.socket, u.pane_id, u.pane_pid, st.get("launch_id"), u.started]
                if st.get("move"):
                    raise errors.not_ready("unit is moving", "unit_moving")
                if claimed and (st.get("delivery_claim") or {}).get("token") != claimed["token"]:
                    raise errors.not_ready("input claim expired", "busy")
                server, pv = _view(u)
                if pv.row.pane_dead:
                    raise errors.not_ready("unit is not running", "not_running")
                rt = runtimes.get(u.runtime) if u.runtime else None
                current = rt.blocked(pv, st) if rt else None
                receipt = st.get("dialog_answer") or {}
                same = receipt.get("identity") == identity and receipt.get("fingerprint") == a.fingerprint
                applied = same and receipt.get("choice") == a.choose
                matches = current and current.fingerprint == a.fingerprint
                if not matches:
                    if applied and (receipt.get("confirmed") or receipt.get("entered")):
                        if not ctx.dry_run:
                            state.update(u.name, dialog_answer={**receipt, "confirmed": True})
                            notify._clear(f"blocked:{u.name}:")
                            policy.audit(ctx, "dialog", {"unit": u.name, "choose": a.choose}, "ok")
                        return {"unit": u.id, "result": "chosen", "chose": a.choose,
                                "option": receipt["option"], "cleared": True}
                    code = "dialog_changed" if current else "dialog_closed"
                    raise errors.not_ready("Dialog changed" if current else "Dialog already closed; this choice was not confirmed",
                                           code, hint=f"airship dialog {u.name}")
                if not 1 <= a.choose <= len(current.options):
                    raise errors.usage("option index is out of range")
                if ctx.dry_run:
                    return {"unit": u.id, "result": "chosen"}
                # A confirmed receipt already observed closure. A currently live menu
                # is a new presentation, even if its question/options are identical.
                if same and receipt.get("confirmed"):
                    same = False
                # A prior Enter may still be processing. Observe it, never submit twice.
                if same and receipt.get("attempted"):
                    if not applied:
                        raise errors.not_ready("Another choice was already submitted for this dialog", "dialog_unconfirmed",
                                               hint=f"airship dialog {u.name}")
                    entered = True
                frame = pv.screen(escapes=True)
                if not entered and frame != previous_frame:
                    key = rt.dialog_key(pv, a.choose)
                    if key not in ("Up", "Down", "Enter"):
                        raise errors.not_ready("This dialog has no supported highlighted option", "dialog_unanswerable",
                                               hint=f"airship attach {u.name}")
                    if key == "Enter":
                        # Persist intent before the irreversible key; uncertainty never causes a resend.
                        state.update(u.name, dialog_answer={"identity": identity, "fingerprint": a.fingerprint,
                                     "choice": a.choose, "option": current.options[a.choose - 1], "attempted": True,
                                     "confirmed": False})
                        entered = True
                    server.send_key(u.pane_id, key)
                    if key == "Enter":
                        saved = (state.get(u.name) or {}).get("dialog_answer") or {}
                        state.update(u.name, dialog_answer={**saved, "entered": True})
                    previous_frame = frame
            if util.monotonic() >= end:
                raise errors.not_ready("Dialog answer was not confirmed; no input will be retried automatically",
                                       "dialog_unconfirmed", hint=f"airship dialog {u.name}",
                                       details={"fingerprint": a.fingerprint, "choice": a.choose, "entered": entered})
            util.sleep(0.05)
    except errors.AirshipError as e:
        policy.audit(ctx, "dialog", {"target": a.target, "choose": a.choose}, e.code)
        raise
    finally:
        if claimed:
            _release(u.name, claimed)


def _queue_entry(item, index):
    if isinstance(item, dict):
        result = dict(item)
    else:
        result = {"text": item}
    result.setdefault("id", "legacy-" + hashlib.sha256(f'{index}:{result["text"]}'.encode()).hexdigest()[:16])
    result.setdefault("status", "pending")
    return result


def cmd_interrupt(ctx: Ctx, a: argparse.Namespace) -> dict:
    """Interrupt a turn under the same claim that fences sends and lifecycle changes."""
    u = _unit(a.target)
    rt = runtimes.get(u.runtime) if u.runtime else None
    if rt is None or not rt.caps.interrupt:
        raise errors.refused("this unit does not support turn interruption", "interrupt_unsupported",
                             hint=f"airship attach {u.id}")
    claimed = None
    try:
        if not ctx.dry_run:
            claimed = claim(u.name)
        with store.locked(store.lock_path(paths.unit_state(u.name))):
            st = state.get(u.name) or {}
            if (st.get("socket"), st.get("pane_id"), st.get("pane_pid"), st.get("started")) != (u.socket, u.pane_id, u.pane_pid, u.started):
                raise errors.not_ready("unit pane changed", "not_running")
            if st.get("move"):
                raise errors.not_ready("unit is moving", "unit_moving")
            if st.get("phase"):
                raise errors.not_ready("unit is refreshing", "refreshing")
            server, pv = _view(u)
            obs = rt.observe(pv, st, {})
            if not obs.turn_active and obs.activity != "working":
                return {"unit": u.id, "result": "not_working"}
        if ctx.dry_run:
            return {"unit": u.id, "result": "interrupted"}
        end = util.monotonic() + 10
        try:
            rt.interrupt(server, u.pane_id)
        except runtimes.base.Unsupported:
            raise errors.refused("runtime cannot interrupt this turn", "interrupt_unsupported",
                                 hint=f"airship attach {u.id}") from None
        except errors.AirshipError as e:
            if e.code != "busy":
                raise
        while True:
            # Never report success for an exited or replaced session.
            fresh = _unit(u.name)
            if (fresh.pane_id, fresh.pane_pid, fresh.session_id) != (u.pane_id, u.pane_pid, u.session_id):
                raise errors.not_ready("session changed during interrupt", "not_running")
            _, pv = _view(u)
            obs = rt.observe(pv, state.get(u.name) or {}, {})
            if pv.row.pane_dead or obs.activity in ("stopped", "done", "failed"):
                raise errors.not_ready("session exited during interrupt", "not_running")
            if not obs.turn_active and obs.activity != "working":
                return {"unit": u.id, "result": "interrupted"}
            if util.monotonic() >= end:
                raise errors.not_ready("unit is still working after interrupt", "interrupt_timeout",
                                       hint=f"airship attach {u.id}")
            util.sleep(0.1)
    finally:
        if claimed:
            _release(u.name, claimed)
