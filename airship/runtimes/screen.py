"""Pure screen parsers, ported from the pane observers."""
from __future__ import annotations


import re

_DIALOG_HINT = re.compile(r"\b(?:esc\s+(?:to |quit|cancel)|enter\s+(?:to |continue|confirm|select)|return\s+(?:to |confirm|select)|to navigate questions|Type your answer)", re.I)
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
            if re.match(r"\d+[.)]\s", text) and menu_region(dialog_lines(screen)):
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


def dialog_lines(screen: str) -> list[str]:
    """Visible bottom region, excluding terminal rules and box furniture."""
    lines = []
    for raw in _SGR.sub("", screen).splitlines():
        line = raw.strip().strip("│┃║╭╮╰╯┌┐└┘ ").strip()
        if line and (any(c.isalnum() for c in line) or line[:1] in ("❯", "›", ">")):
            lines.append(line)
    return lines[-24:]


def composer_visible(frame: str) -> bool:
    # A numbered highlighted answer is a menu cursor, never a composer.
    lines = dialog_lines(frame)
    selected = max((i for i, line in enumerate(lines) if re.match(r"^[❯›>]\s*\d+[.)]\s", line)), default=-1)
    return any(i > selected and line[:1] in ("❯", "›", ">") and not re.match(r"\d+[.)]\s", line[1:].strip())
               for i, line in enumerate(lines) if i >= len(lines) - 5)


def menu_region(lines: list[str]) -> list[str]:
    """Require a selected numbered menu at the live bottom, not a quoted transcript."""
    selected = [i for i, line in enumerate(lines) if re.match(r"^[❯›>]\s*\d+[.)]\s", line)]
    if not selected or composer_visible("\n".join(lines)):
        return []
    start = next((i for i in range(selected[-1], -1, -1)
                  if re.match(r"^(?:[❯›>]\s*)?1[.)]\s", lines[i])), None)
    if start is None:
        return []
    end = next((i for i in range(selected[-1] + 1, len(lines))
                if _DIALOG_HINT.search(lines[i])
                and not re.match(r"^(?:[❯›>]\s*)?\d+[.)]\s", lines[i])), len(lines))
    footer = lines[end:]
    ordinals = [int(m[1]) for line in lines[start:end]
                if (m := re.match(r"^(?:[❯›>]\s*)?(\d+)[.)]\s", line))]
    if len(ordinals) < 2 or ordinals != list(range(1, len(ordinals) + 1)) or len(footer) > 3:
        return []
    if footer and not all(_DIALOG_HINT.search(l) for l in footer):
        return []
    # A question/command immediately above the options belongs to this menu.
    return lines[max(0, start - 4):]


def dialog_options(region: list[str]) -> list[str]:
    out = []
    for line in region:
        match = re.match(r"^(?:[❯›>]\s*)?\d+[.)]\s+(.+)", line)
        if match:
            out.append(match[1])
        elif out:
            if _DIALOG_HINT.search(line):
                break
            out[-1] += " " + line
    return out


def dialog_key(frame: str, choice: int) -> str | None:
    """One navigation key from the current highlight; never emit a printable digit."""
    region = menu_region(dialog_lines(frame))
    for line in region:
        match = re.match(r"^[❯›>]\s*(\d+)[.)]\s", line)
        if match:
            selected = int(match[1])
            return "Enter" if selected == choice else "Down" if selected < choice else "Up"
    return None
