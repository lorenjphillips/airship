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
    lines = _screen.dialog_lines(screen)
    region = _screen.menu_region(lines)
    tail = "\n".join(region)
    # Recovery messages must be anchored UI lines. Transcript prose containing
    # login/trust words, even at the bottom, is not a dialog.
    special = {"login": r"^(?:Not logged in|Invalid API key|Please (?:log|sign) in|/login\b)",
               "trust": r"^(?:Do you trust|Trust (?:this|the))",
               "picker": r"^(?:Select a conversation|Resume Session)",
               "bypass_confirm": r"^(?:Enable bypass permissions|Bypass permissions|Enable dangerous mode|Do you want to (?:enable|use) dangerous mode)"}
    for kind, pattern in special.items():
        matching = [line for line in (region or lines[-4:]) if re.search(pattern, line, re.I)]
        if matching and (region or not _screen.composer_visible("\n".join(lines))):
            return _blocked(kind, "\n".join(matching)[:200], _screen.dialog_options(region))
    if not region:
        return None
    opts = _screen.dialog_options(region)
    question = next((i for i in range(len(region) - 1, -1, -1) if region[i].endswith("?")), None)
    text = "Permission required"
    if question is not None:
        reason = region[question - 1] if question > 0 and not region[question - 1].endswith("?") else ""
        if reason[:1] in ("⏺", "●", "•", "❯", "›", ">"):
            reason = ""
        text = ((reason + " — ") if reason else "") + region[question]
    kind = "question" if re.search(r"Type your answer|What would you|Which |How should|Enter to select", tail, re.I) else "permission"
    return _blocked(kind, text[:200], opts)


def choose_key(screen: str, choice: int) -> str | None:
    return _screen.dialog_key(screen, choice)


def fingerprint(kind: str, text: str, options: list[str]) -> str:
    return hashlib.sha1((kind + "\0" + text + "\0" + "\0".join(options)).encode()).hexdigest()
