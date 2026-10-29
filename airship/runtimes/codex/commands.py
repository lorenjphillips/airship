"""Native skills/list plus the stable Codex TUI command surface.

The app-server does not expose the TUI enum. Keep its presentation order here;
see openai/codex codex-rs/tui/src/{slash_command,bottom_pane/slash_commands}.rs.
"""
from __future__ import annotations

import json
import re
from importlib import resources
from pathlib import Path
import sys

from ... import errors
from ..commands import _cached, _entry, _exchange, _metadata
from .session import _root

_BUILTINS = json.loads(resources.files("airship.data").joinpath("runtime-commands/codex.json").read_text("utf-8"))
_GATED = {"plan": "collaboration_modes", "worktree": "worktrees", "voice": "voice_transcription",
          "goal": "goals", "plugins": "plugins", "usage": "token_activity"}


def discover(cwd: str, *, refresh: bool = False) -> dict:
    return _cached("codex", cwd, refresh, lambda: _load(cwd))


def _load(cwd):
    replies = _exchange(["codex", "app-server"], cwd, [
        ({"id": 1, "method": "initialize", "params": {"clientInfo": {"name": "airship", "version": "1"}}}, lambda d: d.get("id") == 1),
        ({"method": "initialized", "params": {}}, None),
        ({"id": 2, "method": "skills/list", "params": {"cwds": [cwd], "forceReload": True}}, lambda d: d.get("id") == 2),
        ({"id": 3, "method": "config/read", "params": {"cwd": cwd, "includeLayers": False}}, lambda d: d.get("id") == 3),
    ])
    result = replies[1].get("result") or {}
    if not isinstance(result.get("data"), list):
        raise errors.not_ready("Codex did not return skill metadata", "timeout",
                               hint="Update Codex on the unit's host, or open Terminal and use /skills.")
    features = ((replies[2].get("result") or {}).get("config") or {}).get("features") or {}
    rows = []
    for name, description in _BUILTINS:
        if name in _GATED and features.get(_GATED[name]) is False:
            continue
        if name == "app" and sys.platform not in ("darwin", "win32"):
            continue
        rows.append(_entry(name, description, "[name]" if name == "rename" else "", behavior="send" if name == "init" else "terminal"))
    seen = {row["name"] for row in rows}
    for listing in result["data"]:
        if not isinstance(listing, dict):
            continue
        if listing.get("cwd") != cwd:
            continue
        if listing.get("errors"):
            raise errors.not_ready("Some Codex skills could not be loaded", "timeout",
                                   hint="Open Terminal and use /skills to inspect skill loading errors, then retry.")
        for skill in listing.get("skills", []):
            if not isinstance(skill, dict):
                continue
            if not skill.get("enabled", True):
                continue
            name = skill.get("name")
            if not isinstance(name, str):
                continue
            if name in seen:
                continue
            scope = skill.get("scope")
            source = "plugin" if skill.get("pluginId") else {"repo": "project", "user": "user"}.get(scope, "built-in")
            metadata = _metadata(Path(skill["path"])) if isinstance(skill.get("path"), str) else {}
            row = _entry(name, (skill.get("interface") or {}).get("shortDescription") or skill.get("shortDescription") or skill.get("description"),
                         metadata.get("argument-hint"), source, "skill", invocation="$" + str(name))
            if row:
                seen.add(name)
                rows.append(row)
    # Legacy user prompts were removed from the current TUI. Do not advertise stale files there.
    agent = str((replies[0].get("result") or {}).get("userAgent", ""))
    version = re.search(r"\b0\.(\d+)\.", agent)
    if version and int(version[1]) < 160:
        root = _root() / "prompts"
        for path in sorted(root.iterdir()) if root.is_dir() else []:
            if not path.is_file() or path.suffix.lower() != ".md":
                continue
            metadata = _metadata(path)
            prompt = _entry("prompts:" + path.stem, metadata.get("description"),
                            metadata.get("argument-hint") or metadata.get("argument_hint"), "prompt", "custom")
            if prompt and prompt["name"] not in seen:
                rows.append(prompt)
    return {"commands": rows, "mid_message": False, "discovery": "app-server-skills"}
