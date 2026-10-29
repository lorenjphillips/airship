"""Codex approval and request-user-input screen patterns."""
from __future__ import annotations


import hashlib
import re

from ...model import Blocked
from .. import screen as _screen
from ..base import _blocked

PATTERNS: dict[str, list] = {
    "permission": [re.compile(r"Yes, proceed|Yes, just this once|No, and tell Codex what to do differently")],
    "question": [re.compile(r"to navigate questions|Type your answer")],
    "trust": [re.compile(r"Trust this folder\?|Do you trust (?:the contents of )?this directory", re.I)],
    "picker": [re.compile(r"Working directory\s*·\s*resume|Select a session to resume", re.I)],
    "login": [re.compile(r"Sign in with ChatGPT|codex login|Invalid API key|Not logged in", re.I)],
}


def detect(screen: str) -> Blocked | None:
    lines = _screen.dialog_lines(screen)
    region = _screen.menu_region(lines)
    special = {"login": r"^(?:Sign in with ChatGPT|codex login|Invalid API key|Not logged in)",
               "trust": r"^(?:Trust this folder\?|Do you trust (?:the contents of )?this directory)",
               "picker": r"^(?:Working directory\s*·\s*resume|Select a session to resume)"}
    for kind, pattern in special.items():
        matching = [line for line in (region or lines[-4:]) if re.search(pattern, line, re.I)]
        if matching and (region or not _screen.composer_visible("\n".join(lines))):
            return _blocked(kind, "\n".join(matching)[:200], _screen.dialog_options(region))
    if not region:
        return None
    tail = "\n".join(region)
    kind = next((k for k in ("question", "permission") if any(p.search(tail) for p in PATTERNS[k])), None)
    if not kind:
        return None
    text = next((line for line in reversed(region) if line.endswith("?")), "Choose an option" if kind == "question" else "Permission required")
    return _blocked(kind, text, _screen.dialog_options(region))


def choose_key(screen: str, choice: int) -> str | None:
    return _screen.dialog_key(screen, choice)


def fingerprint(kind: str, text: str, options: list[str]) -> str:
    return hashlib.sha1((kind + "\0" + text + "\0" + "\0".join(options)).encode()).hexdigest()
