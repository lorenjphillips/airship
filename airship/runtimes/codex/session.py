"""Exact rollout selection and bounded tail readers; compressed histories degrade safely."""
from __future__ import annotations


import json
import os
import re
from pathlib import Path

from ...host import procs
from ..base import _epoch, _tail, _timestamp

_ID = re.compile(r"[a-fA-F0-9]{8}(?:-[a-fA-F0-9]{4}){3}-[a-fA-F0-9]{12}")


def _root():
    return Path(os.environ.get("CODEX_HOME", Path.home() / ".codex"))


def _meta(path):
    if not path or not Path(path).is_file():
        return {}
    if str(path).endswith(".zst"):
        match = _ID.search(Path(path).name)
        return {"id": match[0]} if match else {}
    try:
        with open(path, encoding="utf-8") as f:
            d = json.loads(f.readline())
        payload = d.get("payload") if isinstance(d, dict) and d.get("type") == "session_meta" else None
        return payload if isinstance(payload, dict) and isinstance(payload.get("id"), str) and _ID.fullmatch(payload["id"]) else {}
    except (OSError, ValueError, AttributeError):
        return {}


def _subagent(meta):
    source = meta.get("thread_source", meta.get("source"))
    return source == "subagent" or isinstance(source, dict) and any(k in source for k in ("subagent", "sub_agent"))


def select(rollouts: list[str], cwd: str) -> str | None:
    matches = []
    for path in dict.fromkeys(rollouts):
        if not is_rollout(path):
            continue
        meta = _meta(path)
        if _subagent(meta):
            continue
        # A compressed file carries no readable cwd: exact open-file ownership is its evidence.
        if not str(path).endswith(".zst") and (not isinstance(meta.get("cwd"), str) or not meta["cwd"] or os.path.realpath(meta["cwd"]) != os.path.realpath(cwd)):
            continue
        if meta.get("id"):
            matches.append(path)
    return matches[0] if len(matches) == 1 else None


def is_rollout(path: str) -> bool:
    return bool(path) and Path(path).name.startswith("rollout-") and bool(_ID.search(Path(path).name)) and str(path).endswith((".jsonl", ".jsonl.zst"))


def open_rollouts(pids: list[int]) -> list[str]:
    root = (_root() / "sessions").resolve()
    return sorted({f for files in procs.open_files(pids).values() for f in files
                   if is_rollout(f) and Path(f).resolve().is_relative_to(root)})


def rollout_path(session_id: str) -> str | None:
    if not isinstance(session_id, str) or not _ID.fullmatch(session_id):
        return None
    try:
        import time
        from ..transcript import _files
        deadline = time.monotonic() + 0.25
        files = [p for directory in ("sessions", "archived_sessions")
                 for p in _files(_root() / directory, deadline=deadline)
                 if p.name.endswith((session_id + ".jsonl", session_id + ".jsonl.zst")) and is_rollout(str(p))]
        return str(max(files, key=lambda p: p.stat().st_mtime)) if files else None
    except OSError:
        return None


def ctx_tokens(path: str | None) -> int | None:
    for d in reversed(_tail(path)):
        p = d.get("payload") or {}
        if p.get("type") == "token_count":
            info = p.get("info")
            usage = info.get("last_token_usage") if isinstance(info, dict) else None
            value = usage.get("input_tokens") if isinstance(usage, dict) else None
            if type(value) is int and value >= 0:
                return value
    return None


def turn(path: str | None) -> dict:
    result = {"active": None, "started": None, "completed": None}
    for d in reversed(_tail(path)):
        p = d.get("payload") or {}
        if d.get("type") == "event_msg" and p.get("type") in ("task_started", "task_complete", "turn_aborted"):
            active = p["type"] == "task_started"
            if result["active"] is None:
                result.update(active=active, completed=None if active else _epoch(d.get("timestamp")),
                              last_agent_message=p.get("last_agent_message") or "")
            if active:
                result["started"] = _timestamp(d.get("timestamp"))
                break
    return result


def last_step(path: str | None) -> str:
    for d in reversed(_tail(path)):
        p = d.get("payload") or {}
        if p.get("type") == "agent_message" and isinstance(p.get("message"), str) and p["message"]:
            return p["message"]
        if isinstance(p.get("last_agent_message"), str) and p["last_agent_message"]:
            return p["last_agent_message"]
        if d.get("type") == "response_item" and p.get("role") == "assistant":
            content = p.get("content")
            texts = [c["text"] for c in content if isinstance(c, dict) and isinstance(c.get("text"), str)] if isinstance(content, list) else []
            if any(texts):
                return "\n".join(texts)
    return ""
