"""Claude records, transcript tails, per-session hooks and reversible folder trust."""
from __future__ import annotations


import json
import glob
import os
import re
import shlex
from pathlib import Path

from ... import paths, store
from ...model import LaunchSpec
from ..base import _json, _tail, _trust_root


def _root():
    return Path(os.environ.get("CLAUDE_CONFIG_DIR", Path.home() / ".claude"))


def project_key(cwd: str) -> str:
    return re.sub(r"[^A-Za-z0-9]", "-", os.path.realpath(cwd))


def pid_session(pid: int) -> dict | None:
    d = _json(_root() / "sessions" / f"{pid}.json")
    return d if isinstance(d, dict) and d.get("pid") == pid and isinstance(d.get("sessionId"), str) and d["sessionId"] else None


def transcript(session_id: str, cwd: str) -> str | None:
    if not isinstance(session_id, str) or not session_id or Path(session_id).name != session_id or "\0" in session_id:
        return None
    p = _root() / "projects" / project_key(cwd) / (session_id + ".jsonl")
    try:
        if p.is_file():
            return str(p)
        import time
        from ..transcript import _files
        matches = [p for p in _files(_root() / "projects", deadline=time.monotonic()+0.25, depth=1)
                   if p.name == session_id + ".jsonl"]
        return str(max(matches, key=lambda f: f.stat().st_mtime)) if matches else None
    except OSError:
        return None


def ctx_tokens(path: str | None) -> int | None:
    for d in reversed(_tail(path)):
        if d.get("type") != "assistant" or d.get("isSidechain"):
            continue
        usage = (d.get("message") or {}).get("usage")
        if isinstance(usage, dict) and usage:
            values = [usage.get(k, 0) for k in ("input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens")]
            if all(type(v) is int and v >= 0 for v in values):
                return int(sum(values))
    return None


def last_assistant_text(path: str | None) -> str:
    for d in reversed(_tail(path)):
        if d.get("type") != "assistant" or d.get("isSidechain"):
            continue
        content = (d.get("message") or {}).get("content") or []
        if isinstance(content, str):
            return content
        if not isinstance(content, list):
            continue
        text = "\n".join(c["text"] for c in content if isinstance(c, dict) and c.get("type") == "text" and isinstance(c.get("text"), str))
        if text:
            return text
    return ""


def trust_folder(path: str) -> dict:
    # ASSUMED(Trust both the launch directory and its checkout root: CLI versions differ on
    # which key a linked worktree is checked against, and either entry is reversible.)
    keys = dict.fromkeys((os.path.realpath(path), _trust_root(path)))
    entries = [_trust_key(key) for key in keys]
    return next((e for e in reversed(entries) if e), {})


def _trust_key(key: str) -> dict:
    # CLAUDE_CONFIG_DIR follows the CLI's custom-home convention.
    root = _root()
    file = Path(str(root) + ".json") if os.environ.get("CLAUDE_CONFIG_DIR") else Path.home() / ".claude.json"
    with store.locked(store.lock_path(file)):
        for _ in range(3):
            try:
                before = file.stat().st_mtime_ns if file.exists() else None
                original = file.read_text() if before is not None else None
                data = json.loads(original) if original is not None else {}
                if not isinstance(data, dict) or not isinstance(data.get("projects", {}), dict):
                    return {}
                project_existed = key in data.get("projects", {})
                project = data.setdefault("projects", {}).setdefault(key, {})
                if not isinstance(project, dict):
                    return {}
                previous = project.get("hasTrustDialogAccepted")
                if previous is True:
                    return {}
                entry = {"kind": "claude_trust", "path": str(file), "key": key, "previous": previous,
                         "before": original, "project_existed": project_existed}
                project["hasTrustDialogAccepted"] = True
                entry["after"] = data
                after = file.stat().st_mtime_ns if file.exists() else None
                if before != after:
                    continue
                def record(d):
                    outside = d.setdefault("outside", [])
                    if not any(e.get("kind") == entry["kind"] and e.get("path") == entry["path"] and e.get("key") == key for e in outside):
                        outside.append(entry)
                store.update_json(paths.install_file(), record)
                store.write_json(file, data)
                return entry
            except (OSError, ValueError):
                return {}
    return {}


def hooks_blocked() -> bool:
    files = [_root() / "settings.json", _root() / "managed-settings.json",
             Path("/Library/Application Support/ClaudeCode/managed-settings.json"),
             Path("/etc/claude-code/managed-settings.json")]
    return any((data := store.read_json(file, {})) and isinstance(data, dict) and
               (data.get("allowManagedHooksOnly") is True or data.get("disableAllHooks") is True)
               for file in files)


def settings_for(spec: LaunchSpec, hook_cmd: list[str]) -> dict:
    events = {"SessionStart": 60, "UserPromptSubmit": 10, "Stop": 30, "StopFailure": 10,
              "Notification": 10, "PreCompact": 10, "SessionEnd": 10}
    settings = {"hooks": {event: [{"hooks": [{"type": "command", "command": shlex.join([*hook_cmd, event]), "timeout": timeout}]}]
                           for event, timeout in events.items()}}
    from .statusline import _settings
    original = _settings(spec.cwd)
    command = [*hook_cmd, "StatusLine"]
    if original.get("command"):
        command.append("--statusline-command=" + original["command"])
    settings["statusLine"] = {**original, "type": "command", "command": shlex.join(command)}
    if spec.permission == "unattended":
        settings["skipDangerousModePermissionPrompt"] = True
    return settings


def map_hook(event: str, payload: dict) -> tuple[str, dict]:
    names = {"SessionStart": "session_start", "UserPromptSubmit": "prompt_submit", "Stop": "stop",
             "StopFailure": "stop_failure", "Notification": "notification", "PreCompact": "pre_compact", "SessionEnd": "session_end"}
    fields = dict(payload)
    fields["transcript"] = payload.get("transcript_path")
    fields["last_message"] = payload.get("last_assistant_message") or last_assistant_text(fields["transcript"])
    fields["notify_type"] = payload.get("notification_type", "")
    fields["last_error"] = payload.get("error") or payload.get("message", "")
    return names.get(event, event), fields
