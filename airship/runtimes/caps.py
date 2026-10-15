"""Per-version capability probes. Unverified behavioural probes remain disabled."""
from __future__ import annotations


import re

from .. import paths, store as _store


def probe(runtime: str, version: str | None, help_text: str) -> dict[str, bool]:
    if runtime == "claude":
        return {"permission_modes": bool(re.search(r"--permission-mode[^\n]*\bauto\b", help_text)),
                "permission_prompts": "--permission-prompts" in help_text,
                "effort_levels": "--effort" in help_text, "agents_json": False}
    return {"approve_for_me": "--approve-for-me" in help_text,
            "trust_override": False, "thread_lock": False, "codex_hooks": False}


def cached(runtime: str, version: str | None) -> dict[str, bool] | None:
    try:
        value = (_store.read_json(paths.state_dir() / "caps.json", {}) or {}).get(runtime, {}).get(version or "unknown")
        return value if isinstance(value, dict) and all(isinstance(v, bool) for v in value.values()) else None
    except (OSError, AttributeError):
        return None


def store(runtime: str, version: str | None, caps: dict[str, bool]) -> None:
    def update(d):
        d.setdefault(runtime, {})[version or "unknown"] = dict(caps)
    _store.update_json(paths.state_dir() / "caps.json", update)
