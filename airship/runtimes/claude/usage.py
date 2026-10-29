"""Per-message token accounting from local transcripts; plan limits remain unknown."""
from __future__ import annotations

from ..usage import _JSONL, _account, _epoch, _number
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
        return {"accounts": [_account(source="local_transcript")], "sessions": totals}
