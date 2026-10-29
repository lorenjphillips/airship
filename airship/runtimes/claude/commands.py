"""Claude's native SDK initialization is authoritative for visible commands."""
from __future__ import annotations

from pathlib import Path

from ... import errors
from ..commands import _cached, _entry, _exchange, _files
from .session import _root

# Local UI commands are absent from older SDK command lists. Keep their execution in the TUI.
_TERMINAL = {
    "model": "Choose a model", "resume": "Resume a conversation", "config": "Open settings",
    "settings": "Open settings", "permissions": "Manage permissions", "allowed-tools": "Manage permissions",
    "login": "Sign in", "logout": "Sign out", "mcp": "Manage MCP servers", "plugin": "Manage plugins",
    "plugins": "Manage plugins", "skills": "Browse skills", "theme": "Choose a theme",
    "help": "Show help", "status": "Show session status", "usage": "Show usage",
    "cost": "Show usage", "stats": "Show usage", "doctor": "Check runtime setup",
    "memory": "Edit memory", "statusline": "Configure the status line", "terminal-setup": "Configure terminal keys",
    "rewind": "Rewind the conversation", "exit": "Exit the runtime", "quit": "Exit the runtime",
    "clear": "Start a new conversation", "new": "Start a new conversation",
}
_BUNDLED = {"batch", "debug", "claude-api", "loop", "simplify", "code-review", "verify", "workflow-authoring"}


def _local(cwd):
    rows = []
    # Nearest project definition wins over user definitions; the native list still decides visibility.
    for parent in (Path(cwd), *Path(cwd).parents):
        rows += _files(parent / ".claude" / "skills", "project")
        rows += _files(parent / ".claude" / "commands", "project", skills=False)
        if (parent / ".git").exists():
            break
    rows += _files(_root() / "skills", "user")
    rows += _files(_root() / "commands", "user", skills=False)
    return {row["name"]: row for row in reversed(rows)}


def discover(cwd: str, *, refresh: bool = False) -> dict:
    return _cached("claude", cwd, refresh, lambda: _load(cwd))


def _load(cwd):
    # No user message, no resume, no inference. Disable hooks and session persistence for this probe.
    replies = _exchange(["claude", "--print", "--input-format", "stream-json", "--output-format", "stream-json",
                         "--verbose", "--no-session-persistence", "--settings", '{"disableAllHooks":true}'], cwd,
                        [({"type": "control_request", "request_id": "commands",
                           "request": {"subtype": "initialize"}},
                          lambda d: d.get("type") == "control_response" and
                          (d.get("response") or {}).get("request_id") == "commands")])
    response = replies[0].get("response") or {}
    payload = response.get("response") or {}
    native = payload.get("commands")
    if response.get("subtype") != "success" or not isinstance(native, list):
        raise errors.not_ready("Claude did not return command metadata", "timeout",
                               hint="Update Claude Code on the unit's host, or open Terminal for its command menu.")
    local = _local(cwd)
    merged = {}
    for item in native:
        if not isinstance(item, dict):
            continue
        name = item.get("name")
        if not isinstance(name, str):
            continue
        own = local.get(name, {})
        builtin = item.get("builtin") is True or name in _TERMINAL or name == "compact"
        source = "built-in" if builtin else own.get("source") or ("prompt" if str(name).startswith(("mcp__", "mcp:")) else "plugin" if item.get("plugin") or ":" in str(name) else "user")
        group = "builtin" if builtin and name not in _BUNDLED else own.get("group", "skill")
        row = _entry(name, item.get("description"), item.get("argumentHint") or own.get("argument_hint"), source, group,
                     "terminal" if item.get("terminalOriented") or builtin and name not in _BUNDLED else "send")
        if row and (name not in merged or builtin):
            merged[name] = row
    # These stable TUI commands are not prompt skills, and are not exposed by older SDKs.
    for name in ("model", "resume", "config", "permissions", "mcp", "help", "clear"):
        merged.setdefault(name, _entry(name, _TERMINAL[name], behavior="terminal"))
    order = {"builtin": 0, "skill": 1, "custom": 2}
    return {"commands": sorted(merged.values(), key=lambda r: order[r["group"]]),
            "mid_message": False, "discovery": "sdk-initialize"}
