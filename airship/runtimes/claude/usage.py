"""Local statusline plan snapshots and per-message transcript token accounting."""
from __future__ import annotations

from ... import util
from ..usage import _JSONL, _account, _epoch, _number, _text, _window
from .session import transcript


def _consume(result, record):
    if record.get("type") != "assistant":
        return
    message = record.get("message")
    if not isinstance(message, dict) or not isinstance(message.get("usage"), dict):
        return
    usage = message["usage"]
    fields = ("input_tokens", "output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens")
    values = [_number(usage.get(field, 0)) for field in fields]
    if any(value is None for value in values) or not any(field in usage for field in fields):
        return
    identity = (record.get("requestId"), message.get("id") or record.get("uuid"))
    if not identity[1]:
        return
    result["messages"][identity] = max(result["messages"].get(identity, 0), int(sum(values)))
    observed = _epoch(record.get("timestamp"))
    if observed is not None:
        result["observed_at"] = max(result["observed_at"] or 0, observed)


def _initial():
    return {"messages": {}, "observed_at": None}


def _accounts(sessions):
    accounts = {}
    for session in sessions:
        snapshot = session.get("usage_snapshot")
        if not isinstance(snapshot, dict):
            continue
        observed_at = _epoch(snapshot.get("observed_at"))
        if observed_at is None:
            continue
        identity = _text(snapshot.get("account"))
        account = accounts.setdefault(identity, {"plan": None, "observed_at": None, "windows": {}})
        if account["observed_at"] is None or observed_at >= account["observed_at"]:
            account.update(plan=_text(snapshot.get("plan")), observed_at=observed_at)
        windows = snapshot.get("windows")
        for native in windows if isinstance(windows, list) else []:
            if not isinstance(native, dict) or not _text(native.get("id")):
                continue
            timestamp = _epoch(native.get("observed_at"))
            if timestamp is None:
                continue
            previous = account["windows"].get(native["id"])
            if previous is None or timestamp >= previous["observed_at"]:
                account["windows"][native["id"]] = _window(native["id"], native, timestamp, util.now())
    return [_account(identity, account["plan"], account["observed_at"], list(account["windows"].values()), "local_statusline")
            for identity, account in accounts.items()] or [_account(source="local_transcript")]


class _Reader:
    def __init__(self):
        self.reader = _JSONL()

    def usage(self, sessions):
        totals = {}
        for session in sessions:
            session_id = session.get("session_id")
            if not session_id:
                continue
            path = transcript(session_id, session.get("dir") or "")
            result = self.reader.read(path, _consume, _initial) if path else _initial()
            totals[session_id] = {"tokens": sum(result["messages"].values()) if result["messages"] else None,
                                  "observed_at": result["observed_at"]}
        return {"accounts": _accounts(sessions), "sessions": totals}
