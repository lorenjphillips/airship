"""Runtime-neutral usage normalization and read-only incremental JSONL input."""
from __future__ import annotations

import json
import math
from datetime import datetime
from pathlib import Path


def _number(value):
    return value if type(value) in (int, float) and math.isfinite(value) and value >= 0 else None


def _epoch(value):
    parsed = _number(value)
    if parsed is None and isinstance(value, str):
        try:
            date = datetime.fromisoformat(value.replace("Z", "+00:00"))
            parsed = date.timestamp() if date.tzinfo is not None else None
        except (ValueError, OverflowError, OSError):
            pass
    return parsed if parsed is not None and 0 <= parsed <= 253402300799 else None


def _text(value):
    return value if isinstance(value, str) and 0 < len(value) <= 128 and not any(ord(c) < 32 for c in value) else None


def _window(name, native, observed_at, now):
    native = native if isinstance(native, dict) else {}
    percent = _number(native.get("used_percent"))
    if percent is not None and percent > 100:
        percent = None
    reset = _epoch(native.get("resets_at"))
    freshness = "unknown" if observed_at is None else "stale" if now - observed_at > 900 or observed_at > now + 60 else "fresh"
    state = "reset_passed" if reset is not None and reset <= now else freshness
    return {"id": name, "used_percent": None if state == "reset_passed" else percent,
            "reported_used_percent": percent, "window_minutes": _number(native.get("window_minutes")),
            "resets_at": reset, "observed_at": observed_at, "freshness": freshness, "state": state}


def _account(account=None, plan=None, observed_at=None, windows=None, source=None):
    return {"account": account, "plan": plan, "observed_at": observed_at, "windows": windows or [], "source": source}


class _JSONL:
    def __init__(self):
        self.files = {}

    def read(self, path, consume, initial):
        path = Path(path)
        try:
            stat = path.stat()
            key = str(path)
            entry = self.files.get(key)
            identity = (stat.st_dev, stat.st_ino)
            if not entry or entry[0] != identity or stat.st_size < entry[1] or (stat.st_size == entry[1] and stat.st_mtime_ns != entry[2]):
                entry = (identity, 0, stat.st_mtime_ns, initial())
            _, offset, _, result = entry
            with path.open("rb") as stream:
                stream.seek(offset)
                while line := stream.readline(4 * 1024 * 1024 + 1):
                    oversized = len(line) > 4 * 1024 * 1024
                    while oversized and line and not line.endswith(b"\n"):
                        line = stream.readline(4 * 1024 * 1024 + 1)
                    if not line.endswith(b"\n"):
                        break
                    offset = stream.tell()
                    if oversized:
                        continue
                    try:
                        record = json.loads(line)
                        if isinstance(record, dict):
                            consume(result, record)
                    except (ValueError, TypeError, AttributeError, OverflowError):
                        continue
            self.files[key] = (identity, offset, stat.st_mtime_ns, result)
            return result
        except (OSError, ValueError):
            return initial()
