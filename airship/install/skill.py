"""Generate an optional runtime skill and record its ownership."""
from __future__ import annotations

import os
from pathlib import Path
from typing import TYPE_CHECKING

from .. import errors, paths, store, transport
from . import _digest, _record


if TYPE_CHECKING:
    import argparse
    from ..context import Ctx


def install(ctx, target: str) -> dict:
    if target not in ("claude", "codex", "print"):
        raise errors.usage("skill target must be claude, codex or print", "invalid_value")
    result = transport.call(ctx.cfg, ctx.host_id, ["guide", "--for", "external", "--format", "skill"])
    if not result.ok:
        raise errors.AirshipError.from_json(result.error)
    content = result.data.get("text", "")
    if target == "print":
        if not ctx.json:
            ctx.raw_output = content
        return {"target": target, "files": [], "text": content}
    root = Path(os.environ.get("CLAUDE_CONFIG_DIR", str(Path.home() / ".claude"))) if target == "claude" else Path(os.environ.get("CODEX_HOME", str(Path.home() / ".codex")))
    dest = root.expanduser().absolute() / "skills" / "airship"
    records = store.read_json(paths.install_file(), {}).get("outside", [])
    owned = next((r for r in records if r.get("kind") == "skill" and r.get("path") == str(dest)), None)
    if dest.exists() and (not owned or owned.get("digest") != _digest(dest)):
        raise errors.refused("skill directory already exists or was changed", "already_exists", hint=str(dest))
    if dest.is_symlink():
        raise errors.refused("skill directory is a symlink", "already_exists")
    if not ctx.dry_run:
        parents = list((owned or {}).get("created_parents", []))
        p = dest.parent
        while not p.exists():
            if str(p) not in parents:
                parents.append(str(p))
            p = p.parent
        store.write_text(dest / "SKILL.md", content)
        _record("skill", dest, digest=_digest(dest), created_parents=parents)
    return {"target": target, "files": [str(dest / "SKILL.md")]}


def cmd_skill_install(ctx: Ctx, a: argparse.Namespace) -> dict:
    return install(ctx, "claude" if a.claude else "codex" if a.codex else "print")
