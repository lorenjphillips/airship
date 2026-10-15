"""Pure screen parsers, ported from the pane observers."""
from __future__ import annotations


import re

_SGR = re.compile(r"\x1b\[([0-9;:]*)m|\x1b\[[0-9;?]*[A-Za-z]")


def undimmed(screen: str) -> str:
    out, dim, pos = [], False, 0
    for m in _SGR.finditer(screen):
        if not dim:
            out.append(screen[pos:m.start()])
        pos = m.end()
        if m.group(1) is None:
            continue
        ps = m.group(1).replace(":", ";").split(";") if m.group(1) else ["0"]
        i = 0
        while i < len(ps):
            p = ps[i]
            if p in ("38", "48", "58"):
                i += 2 if i + 1 < len(ps) and ps[i + 1] == "5" else 4
            elif p in ("", "0", "22"):
                dim = False
            elif p == "2":
                dim = True
            i += 1
    if not dim:
        out.append(screen[pos:])
    return "".join(out)


def input_draft(screen: str) -> str:
    tail = "\n".join(screen.splitlines()[-25:])
    for line in reversed(tail.splitlines()):
        s = undimmed(line).strip().strip("│").strip()
        if s[:1] in ("›", "❯", ">"):
            text = s[1:].strip()
            if re.match(r"\d+[.)]\s", text) and "esc to cancel" in tail.lower() and len(options(tail)) > 1:
                return ""
            return text
    return ""


def last_line(screen: str) -> str:
    for line in reversed(_SGR.sub("", screen).splitlines()):
        s = line.strip().strip("│╭╮╰╯─┌┐└┘ ").strip()
        if s.startswith("Pane is dead"):
            continue
        if s and not set(s) <= set("─━═-_>›❯ .·"):
            return s[:160]
    return ""


def busy_hint(screen: str) -> str:
    tail = "\n".join([s for s in _SGR.sub("", screen).splitlines() if s.strip()][-12:])
    return "esc to interrupt" if "esc to interrupt" in tail.lower() else ""


def question_tail(screen: str) -> str:
    t = re.sub(r"\*\*|__|`", "", screen or "").rstrip().rstrip(")\"' ").rstrip()
    if not t.endswith("?"):
        return ""
    return " ".join(re.split(r"(?<=[.!:])\s+|\n", t)[-1].split())[-200:]


def options(screen: str) -> list[str]:
    out = []
    for line in _SGR.sub("", screen).splitlines():
        m = re.match(r"^[\s│❯›>]*\d+[.)]\s+(.+?)\s*[│]?\s*$", line)
        if m:
            out.append(m[1].strip())
    return out
