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
    plain = re.sub(r"\x1b\[[0-9;:]*m", "", screen)
    tail = "\n".join([l for l in plain.splitlines() if l.strip()][-20:])
    kind = next((k for k in ("login", "trust", "picker", "question", "permission")
                 if any(p.search(tail) for p in PATTERNS[k])), None)
    if not kind:
        return None
    if kind in ("login", "trust", "picker"):
        matching = [line.strip(" │") for line in tail.splitlines() if any(p.search(line) for p in PATTERNS[kind])]
        return _blocked(kind, "\n".join(matching)[:200], _screen.options(tail))
    text = next((l.strip(" │") for l in reversed(tail.splitlines()) if l.strip(" │").endswith("?")), "Choose an option" if kind == "question" else "Permission required")
    return _blocked(kind, text, _screen.options(tail))


def fingerprint(kind: str, text: str, options: list[str]) -> str:
    return hashlib.sha1((kind + "\0" + text + "\0" + "\0".join(options)).encode()).hexdigest()
