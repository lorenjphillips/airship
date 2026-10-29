"""Claude confirmation, trust and authentication screen patterns."""
from __future__ import annotations


import hashlib
import re

from ...model import Blocked
from .. import screen as _screen
from ..base import _blocked

PATTERNS: dict[str, list] = {
    "login": [re.compile(r"/login|Invalid API key|\bLOGIN\b|Not logged in", re.I)],
    "trust": [re.compile(r"trust (?:this|the) (?:folder|directory)|trust the files", re.I)],
    "picker": [re.compile(r"Select a conversation|Resume Session", re.I)],
    "permission": [re.compile(r"Esc to cancel", re.I)],
    "bypass_confirm": [re.compile(r"bypass permissions(?! on)|dangerous mode", re.I)],
}


def detect(screen: str) -> Blocked | None:
    lines = [re.sub(r"\x1b\[[0-9;:]*m", "", l).strip().strip("│╭╮╰╯─ ").strip() for l in screen.splitlines()]
    lines = [l for l in lines if l][-14:]
    tail = "\n".join(lines)
    kind = next((k for k in ("login", "trust", "bypass_confirm", "picker")
                 if any(p.search(tail) for p in PATTERNS[k])), None)
    is_menu = any("esc to cancel" in l.lower() for l in lines) and any(re.match(r"❯\s*\d+\.\s", l) for l in lines)
    if not kind and not is_menu:
        return None
    opts = _screen.options(tail)
    if kind:
        matching = [line for line in lines if any(p.search(line) for p in PATTERNS[kind])]
        return _blocked(kind, "\n".join(matching)[:200], opts)
    text = "Permission required"
    for i in range(len(lines) - 1, -1, -1):
        if lines[i].endswith("?"):
            reason = lines[i - 1] if i > 0 and not lines[i - 1].endswith("?") else ""
            text = ((reason + " — ") if reason else "") + lines[i]
            break
    if not kind:
        kind = "question" if re.search(r"Type your answer|What would you|Which |How should|Enter to select", tail, re.I) else "permission"
    if kind == "question" and text == "Permission required":
        text = "Choose an option"
    return _blocked(kind, text[:200], opts)


def fingerprint(kind: str, text: str, options: list[str]) -> str:
    return hashlib.sha1((kind + "\0" + text + "\0" + "\0".join(options)).encode()).hexdigest()
