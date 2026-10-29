"""Locked decisions inbox and verbatim answer relay."""
from __future__ import annotations


import secrets
from pathlib import Path
from typing import TYPE_CHECKING

from .. import errors, paths, store, util
from ..model import ASK_LIMITS, DELIVERY_CHANNELS, Decision
from . import notify, policy

if TYPE_CHECKING:
    import argparse
    from ..context import Ctx


def _lock():
    return store.locked(paths.decisions_dir() / ".lock")


def _all() -> list[Decision]:
    out = []
    for p in paths.decisions_dir().glob("*.json"):
        doc = store.read_json(p)
        if isinstance(doc, dict) and doc.get("id"):
            out.append(Decision.from_json(doc))
    return sorted(out, key=lambda d: (d.created, d.id))


def _write(d):
    store.write_json(paths.decision_file(d.id), d.to_json())


def _asker_key(asker):
    return ("unit", asker.get("unit")) if asker.get("kind") == "unit" else ("label", asker.get("label"))


def ask(ctx, question: str, rec: str, options: list[str], context: str, as_label: str | None) -> Decision:
    asker = policy.asker_for(ctx, as_label)
    options = list(options or [])
    if not question.strip() or not rec.strip():
        raise errors.usage("question and recommendation must be non-empty")
    fields = [("question", question), ("rec", rec), ("context", context)]
    fields.extend(("option", o) for o in options)
    if len(options) > ASK_LIMITS["options"]:
        raise errors.usage("at most 6 options", "field_too_long")
    for field, text in fields:
        if len(text) > ASK_LIMITS[field]:
            raise errors.usage(f"{field} exceeds {ASK_LIMITS[field]} characters", "field_too_long",
                               details={"field": field, "cap": ASK_LIMITS[field]})
        policy.forbid_forgery(text, field=field)
    with _lock():
        opened = open_()
        if sum(_asker_key(d.asker) == _asker_key(asker) for d in opened) >= notify._conf(ctx.cfg, "decisions.max_open", 5):
            raise errors.refused("asker has reached its open decision cap", "ask_cap",
                                 hint="batch related questions or wait for answers")
        if asker["kind"] == "external" and sum(d.asker.get("kind") == "external" for d in opened) >= notify._conf(ctx.cfg, "decisions.max_open_external", 20):
            raise errors.refused("host has reached its external decision cap", "ask_cap_host")
        d = Decision(id="d-" + secrets.token_hex(6), host=ctx.host_id, asker=asker,
                     created=util.now(), question=question, recommendation=rec, options=options,
                     context=context, delivery="pane" if asker["kind"] == "unit" else "poll")
        if not ctx.dry_run:
            _write(d)
    if not ctx.dry_run:
        notify.emit("decision", "Decision requested", question, fingerprint=d.id)
    return d


def open_() -> list[Decision]:
    return [d for d in _all() if d.status in ("open", "moving", "delivery_unknown")]


def _is_unknown(d):
    return d.status == "delivery_unknown" or d.status == "moving" and d.moving_from_status == "delivery_unknown"


def _unknown(d):
    public = _public(d)
    pending = public["delivery_pending"]
    return errors.not_ready("Answer confirmation is pending" if pending else
                            "Answer delivery is unknown; it will never be replayed automatically",
                            "decision_delivery_unknown", hint="Wait for confirmation; do not re-answer" if pending else _delivery_hint(d),
                            data={"decision": public, "delivery": "unconfirmed" if pending else "delivery_unknown"})


def _delivery_hint(d):
    return ("Check Terminal for " + d.asker.get("unit", "the asker") +
            "; then close this record with airship decisions resolve " + d.id + " --operator --host " + d.host)


def get(id: str) -> Decision:
    doc = store.read_json(paths.decision_file(id))
    if not isinstance(doc, dict):
        raise errors.not_found(f"no decision {id}", "decision_not_found")
    return Decision.from_json(doc)


def answer(ctx, id: str, text: str | None = None, accept: bool = False, choose: int | None = None, operator: bool = False) -> dict:
    policy.require_operator(ctx, operator)
    try:
        if sum((text is not None, accept, choose is not None)) != 1:
            raise errors.usage("choose exactly one of --text, --accept or --choose")
        if not ctx.dry_run:
            from . import delivery
            delivery._reconcile_answers(get(id).asker.get("unit"))
        with _lock():
            d = get(id)
            if _is_unknown(d):
                raise _unknown(d)
            if d.status == "moving":
                raise errors.not_ready("decision is moving", "decision_moving")
            if d.status != "open":
                raise errors.refused("decision is already answered", "already_answered",
                                     details={"decision": d.to_json()})
            if choose is not None and (isinstance(choose, bool) or not 1 <= choose <= len(d.options)):
                raise errors.usage("option index is out of range")
            value = d.recommendation if accept else d.options[choose - 1] if choose is not None else text.rstrip()
            if d.action and (accept or value == d.recommendation):
                raise errors.refused("This action needs its operator approval command", "operator_only",
                                     hint="Review the action in the app")
            d.answer, d.answered, d.status = value, util.now(), "answered"
            c = ctx.caller
            d.answered_by = {"kind": "operator", "client": c.client, "host": c.host,
                             "tty": c.tty, "ssh_client": c.ssh_client}
            if ctx.dry_run:
                return {"decision": _public(d), "delivery": "queued" if d.delivery == "pane" else "poll", "reason": None}
            _write(d)
        policy.audit(ctx, "answer", {"id": id}, "ok")
    except errors.AirshipError as e:
        policy.audit(ctx, "answer", {"id": id}, e.code)
        raise
    result = "poll"
    reason = None
    if d.delivery == "pane":
        from . import delivery
        name = d.asker["unit"]
        delivery.deliver_answers(name, pending_answers(name))
        result = "unconfirmed" if _is_unknown(get(id)) else "sent" if get(id).delivered else "queued"
        if result == "unconfirmed":
            reason = "Confirmation pending; this answer will never be replayed automatically"
        if result == "queued":
            try:
                u = delivery._unit(name)
                reason = delivery.ready(u, delivery._view(u)[1]) or "delivery not confirmed"
            except errors.AirshipError as e:
                reason = e.message
    return {"decision": _public(get(id)), "delivery": result, "reason": reason}


def accept_all(ctx, ids: list[str] | None = None, asker: str | None = None) -> dict:
    policy.require_operator(ctx, True)
    accepted, skipped = [], []
    for d in open_():
        if _is_unknown(d):
            continue
        if ids is not None and d.id not in ids or asker and _asker_key(d.asker)[1] != asker:
            continue
        try:
            answer(ctx, d.id, accept=True, operator=True)
            accepted.append(d.id)
        except errors.AirshipError as e:
            skipped.append({"id": d.id, "error": e.to_json()})
    result = {"accepted": accepted, "skipped": skipped}
    if skipped:
        raise errors.AirshipError("partial", "some decisions could not be accepted", data=result)
    return result


def answer_message(d: Decision) -> str:
    return f"[answer {d.id}] Q: {d.question} — A: {d.answer}"


def pending_answers(unit: str) -> list[Decision]:
    return sorted([d for d in _all() if d.status == "answered" and not d.delivered and
                   d.delivery == "pane" and d.asker.get("kind") == "unit" and d.asker.get("unit") == unit],
                  key=lambda d: (d.answered or 0, d.created, d.id))


def mark_delivered(id: str, via: str) -> None:
    if via not in DELIVERY_CHANNELS:
        raise errors.usage("invalid delivery channel")
    with _lock():
        d = get(id)
        if d.status == "answered" and not d.delivered:
            d.delivered, d.delivered_at, d.delivered_via = True, util.now(), via
            _write(d)


def _claim(unit: str, via: str, ids=None) -> list[Decision]:
    with _lock():
        ds = [d for d in pending_answers(unit) if ids is None or d.id in ids]
        for d in ds:
            if via == "send":
                # Persist uncertainty before any possible native input, including
                # process death. Only a confirmed send may turn this into delivered.
                d.status, d.delivered = "delivery_unknown", False
                d.delivered_at, d.delivered_via = util.now(), via
                _write(d)
            else:
                mark_delivered(d.id, via)
        return ds


def _confirm(ds):
    with _lock():
        for old in ds:
            d = get(old.id)
            if d.status == "delivery_unknown":
                d.status, d.delivered = "answered", True
                d.delivered_at = util.now()
                d.delivery_error, d.delivery_hint, d.delivery_pending = None, None, False
                _write(d)


def _revert(ds, *, input_attempted=False, error=None):
    with _lock():
        for old in ds:
            d = get(old.id)
            if d.status != "delivery_unknown":
                continue
            if input_attempted:
                d.delivery_error = error
                _write(d)
                continue
            d.status = "answered"
            d.delivered, d.delivered_at, d.delivered_via = False, None, None
            d.delivery_attempt = None
            _write(d)


def park(unit: str, move_id: str) -> list[str]:
    ids = []
    with _lock():
        for d in _all():
            if d.asker.get("kind") == "unit" and d.asker.get("unit") == unit and (d.status in ("open", "delivery_unknown") or d.status == "answered" and not d.delivered):
                d.moving_from_status, d.status, d.moving_to = d.status, "moving", move_id
                _write(d)
                ids.append(d.id)
            elif d.status == "moving" and d.moving_to == move_id and d.asker.get("unit") == unit:
                ids.append(d.id)
    return ids


def unpark(ids: list[str]) -> None:
    with _lock():
        for id in ids:
            d = get(id)
            if d.status == "moving":
                d.status = d.moving_from_status or ("answered" if d.answer is not None else "open")
                d.moving_from_status, d.moving_to = None, None
                _write(d)


def install_parked(files: list[str]) -> list[str]:
    ids = []
    with _lock():
        for file in files:
            d = Decision.from_json(store.read_json(Path(file)))
            p = paths.decision_file(d.id)
            if p.exists():
                existing = get(d.id)
                if existing.asker != d.asker or existing.question != d.question:
                    raise errors.refused("decision id collision", "already_exists")
            else:
                d.moving_from_status = d.moving_from_status or d.status
                d.status = "moving"
                _write(d)
            ids.append(d.id)
    return ids


def wait(id: str, timeout: float) -> Decision:
    end = util.monotonic() + max(0, timeout)
    while True:
        from . import delivery
        delivery._reconcile_answers(get(id).asker.get("unit"))
        with _lock():
            d = get(id)
            if _is_unknown(d):
                raise _unknown(d)
            if d.status == "resolved":
                return d
            if d.status == "answered":
                if d.delivery == "poll":
                    mark_delivered(id, "poll")
                    d = get(id)
                return d
        remaining = end - util.monotonic()
        if remaining <= 0:
            raise errors.not_ready("decision is not answered", "not_answered", data={"decision": d.to_json()})
        util.sleep(min(2, remaining))


def _public(d):
    from . import state, history
    d.age_s = max(0, util.now() - d.created)
    d.delivery_pending = bool(_is_unknown(d) and d.delivery_attempt and
                              util.now_f() < d.delivery_attempt["at"] + 10)
    d.delivery_hint = _delivery_hint(d) if _is_unknown(d) and not d.delivery_pending else None
    if d.asker.get("kind") == "unit":
        name = d.asker["unit"]
        d.asker_live = bool(state.get(name)) or bool(history.records(name=name))
    result = d.to_json()
    result.pop("delivery_attempt", None)  # Native receipt bookkeeping is host-local.
    return result


def _prune(cfg):
    cutoff = util.now() - notify._conf(cfg, "decisions.keep_days", 90) * 86400
    with _lock():
        for d in _all():
            if ((d.status == "answered" and d.delivered and (d.answered or d.created) < cutoff)
                    or (d.status == "resolved" and (d.resolved_at or d.created) < cutoff)):
                paths.decision_file(d.id).unlink()


def cmd_ask(ctx: Ctx, a: argparse.Namespace) -> dict:
    d = ask(ctx, a.question, a.rec, a.option or [], a.context or "", a.as_)
    hint = f"poll with airship decisions get {d.id} --wait 3600" if d.delivery == "poll" else f"the answer arrives as [answer {d.id}]"
    return {"decision": d.to_json(), "delivery": d.delivery, "hint": hint}


def cmd_answer(ctx: Ctx, a: argparse.Namespace) -> dict:
    if a.accept_all:
        policy.require_operator(ctx, a.operator)
        return accept_all(ctx, a.ids.split(",") if a.ids else None, a.asker)
    return answer(ctx, a.id, a.text, a.accept, a.choose, a.operator)


def cmd_decisions_ls(ctx: Ctx, a: argparse.Namespace) -> dict:
    if not ctx.dry_run:
        from . import delivery
        delivery._reconcile_answers()
    ds = _all() if a.status == "all" else open_() if a.status == "open" else [d for d in _all() if d.status == a.status]
    return {"decisions": [_public(d) for d in ds if not a.asker or _asker_key(d.asker)[1] == a.asker]}


def cmd_decisions_get(ctx: Ctx, a: argparse.Namespace) -> dict:
    if not ctx.dry_run:
        from . import delivery
        delivery._reconcile_answers(get(a.id).asker.get("unit"))
    d = wait(a.id, a.wait) if a.wait is not None else get(a.id)
    if d.status == "answered" and d.delivery == "poll":
        mark_delivered(d.id, "poll")
        d = get(d.id)
    return {"decision": _public(d)}


def cmd_decisions_resolve(ctx: Ctx, a: argparse.Namespace) -> dict:
    policy.require_operator(ctx, a.operator)
    try:
        # Match the delivery lock order and do not close a live input attempt.
        d = get(a.id)
        name = d.asker.get("unit")
        with store.locked(store.lock_path(paths.unit_state(name))) if name else _lock():
            from . import state
            active = ((state.get(name) or {}).get("delivery_claim") or {}) if name else {}
            if active and util.now_f() - active.get("at", 0) < 120:
                raise errors.not_ready("answer delivery is still in progress", "busy")
            with _lock():
                d = get(a.id)
                if d.status == "moving":
                    raise errors.not_ready("decision is moving; resolve after the move", "decision_moving")
                if d.status not in ("delivery_unknown", "resolved"):
                    raise errors.not_ready("decision has no uncertain delivery to resolve", "decision_not_unknown")
                if d.status != "resolved":
                    d.status, d.resolved_at = "resolved", util.now()
                    if not ctx.dry_run:
                        if active:
                            # A paused sender must fail its token check if it resumes.
                            state.update(name, delivery_claim={})
                        _write(d)
        policy.audit(ctx, "decisions resolve", {"id": a.id}, "ok")
        return {"decision": _public(d)}
    except errors.AirshipError as e:
        policy.audit(ctx, "decisions resolve", {"id": a.id}, e.code)
        raise
