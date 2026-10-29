"""Plan snapshots and cumulative session tokens from local rollouts only."""
from __future__ import annotations

from ... import util
from ..base import _tail
from ..usage import _account, _epoch, _number, _text, _window
from .session import _root, _meta


def _consume(result, record):
    payload = record.get("payload")
    if not isinstance(payload, dict):
        return
    if record.get("type") == "session_meta":
        result["session_id"] = _text(payload.get("id"))
        result["account"] = _text(payload.get("creator_account_id"))
    if record.get("type") != "event_msg" or payload.get("type") != "token_count":
        return
    observed = _epoch(record.get("timestamp"))
    info = payload.get("info")
    total = info.get("total_token_usage") if isinstance(info, dict) else None
    if isinstance(total, dict):
        input_tokens, output_tokens = _number(total.get("input_tokens")), _number(total.get("output_tokens"))
        if input_tokens is not None and output_tokens is not None:
            result["tokens"] = int(input_tokens + output_tokens)
            result["observed_at"] = observed
    limits = payload.get("rate_limits")
    if isinstance(limits, dict) and observed is not None:
        limit_id = _text(limits.get("limit_id")) or "default"
        old = result["limits"].get(limit_id)
        if old is None or observed >= old[0]:
            result["limits"][limit_id] = (observed, limits)


def _initial():
    return {"session_id": None, "account": None, "tokens": None, "observed_at": None, "limits": {}}


class _Reader:
    def __init__(self):
        self.cache = {}
        self.discovered_at = None
        self.files = []
        self.root = None

    def usage(self, sessions):
        now = util.now()
        root = _root()
        if self.root != root or self.discovered_at is None or now < self.discovered_at or now - self.discovered_at >= 60:
            self.root = root
            try:
                self.files = list((root / "sessions").glob("**/rollout-*.jsonl"))
            except OSError:
                self.files = []
            self.discovered_at = now
        accounts, totals = {}, {}
        for path in self.files:
            try:
                stat = path.stat()
                stamp = (stat.st_ino, stat.st_size, stat.st_mtime_ns)
                cached = self.cache.get(str(path))
                if cached and cached[0] == stamp:
                    result = cached[1]
                else:
                    result = _initial()
                    _consume(result, {"type": "session_meta", "payload": _meta(str(path))})
                    for record in _tail(str(path)):
                        _consume(result, record)
                    self.cache[str(path)] = (stamp, result)
            except OSError:
                continue
            totals[result["session_id"]] = {"tokens": result["tokens"], "observed_at": result["observed_at"]}
            key = result["account"]
            account = accounts.setdefault(key, {"limits": {}, "plan": None, "observed_at": None})
            for limit_id, (observed, limits) in result["limits"].items():
                old = account["limits"].get(limit_id)
                if old is None or observed >= old[0]:
                    account["limits"][limit_id] = (observed, limits)
                if account["observed_at"] is None or observed >= account["observed_at"]:
                    account.update(plan=_text(limits.get("plan_type")), observed_at=observed)
        rows = []
        for identity, account in accounts.items():
            windows = []
            for limit_id, (observed, limits) in sorted(account["limits"].items()):
                for name in ("primary", "secondary"):
                    if isinstance(limits.get(name), dict):
                        windows.append(_window(f"{limit_id}:{name}", limits[name], observed, now))
            rows.append(_account(identity, account["plan"], account["observed_at"], windows, "local_rollout"))
        return {"accounts": rows or [_account()], "sessions": {s["session_id"]: totals.get(s["session_id"], {"tokens": None, "observed_at": None}) for s in sessions if s.get("session_id")}}
