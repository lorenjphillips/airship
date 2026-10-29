"""`airship guide`: the agent-facing guide, generated from the catalog plus live data (cli.md §7.1).

Live inventory, identity, roles and tier settings are resolved for each invocation.
"""

from __future__ import annotations

from importlib import resources
from typing import TYPE_CHECKING, Any

from .. import VERSION, errors
from . import catalog

if TYPE_CHECKING:
    import argparse

    from ..context import Ctx

AUDIENCES = ("external", "orchestrator", "lane")
FORMATS = ("md", "skill", "agents-md")
MAX_LINES = 300

# Commands each audience should know first (all others are one `airship commands` away).
_FOCUS: dict[str, tuple[str, ...]] = {
    "external": ("whoami", "status", "ls", "show", "peek", "wait", "start", "lane", "lane run",
                 "send", "stop", "restart", "adopt", "ask", "decisions get", "decisions ls",
                 "move check", "move", "history ls", "framework describe", "models ls", "models defaults"),
    "orchestrator": ("whoami", "status", "ls", "show", "peek", "wait", "lane", "lane run",
                     "start", "send", "stop", "restart", "ask", "decisions ls", "move check",
                     "move", "tiers ls", "role ls", "history ls", "models ls", "models defaults"),
    "lane": ("whoami", "status", "show", "peek", "send", "decisions ls"),
}

_RULES: dict[str, list[str]] = {
    "common": [
        "Use `airship send` to talk to a unit; never raw `tmux send-keys`. `send` checks the "
        "unit's ready gate (idle, no dialog, no unsent draft) and exits 5 when it is closed; add "
        "`--queue` to deliver at the next ready point.",
        "Never answer decisions. `answer` is operator-only; agents are refused.",
        "Never write text that starts like `[answer …]`: only airship's relay writes it, and "
        "anything resembling it is refused (exit 6 `answer_forgery`).",
        "Use `--json` and branch on the exit code and `error.code`, not on text output.",
        "`airship tour` and the `stub` runtime (`AIRSHIP_TEST=1 airship start <name> --runtime stub`) "
        "exercise every command without a runtime login.",
    ],
    "external": [
        "To ask the operator something, use `airship ask --as <label> --question … --rec …`, "
        "then poll `airship decisions get <id> --wait 3600` for the answer.",
        "Your recommendation (`--rec`) must be correct if accepted verbatim.",
    ],
    "orchestrator": [
        "Ask with `airship ask --question … --rec …`; the answer arrives in your pane as a "
        "message starting with `[answer <id>]`. Keep working on other things meanwhile.",
        "Launch work as lanes (`airship lane <role> <ref>`, or `airship lane run <name> -- argv`).",
    ],
    "lane": [
        "Lanes never ask, even with `--as`: finish your task, or end with `BLOCKED:` lines "
        "that say what you need.",
    ],
}

_EXIT_NOTES: dict[int, str] = {
    3: "no host has capacity; nothing changed. Retry later or pick another host.",
    5: "not ready (busy, dialog, draft, moving, timeout); nothing changed. Retry.",
    6: "refused by policy; read `error.hint` for the remedy.",
    10: "move rolled back; the unit runs on the source with its work intact.",
    11: "move frozen: the unit runs nowhere; `airship move resume <id>`.",
    12: "move committed, source cleanup pending; `airship move resume <id>`, never roll back.",
    13: "a move is still in progress; `airship move wait <id>`.",
}


def _template() -> str:
    return resources.files("airship.data").joinpath("guide.md.tmpl").read_text("utf-8")


def _caller(ctx: Ctx) -> Any | None:
    try:
        return ctx.caller
    except errors.AirshipError:
        return None


def _audience(ctx: Ctx, for_: str) -> str:
    if for_ in AUDIENCES:
        return for_
    c = _caller(ctx)
    if c is not None and getattr(c, "kind", "") == "unit":
        caps = getattr(c, "caps", None)
        if caps is not None and getattr(caps, "oneshot", False):
            return "lane"
        if caps is not None and getattr(caps, "inbox", False):
            return "orchestrator"
    return "external"


def _whoami(ctx: Ctx) -> str:
    c = _caller(ctx)
    if c is None:
        return ("Caller identity could not be resolved. Run `airship whoami`; treat yourself as an outside caller.")
    if getattr(c, "kind", "") == "unit":
        return (f"You are unit `{c.unit}` ({c.role}) on host `{c.host}`, identified by "
                f"{c.source}.")
    return (f"You are an outside caller on host `{getattr(c, 'host', '?')}` "
            f"(client: {getattr(c, 'client', 'cli')}).")


def _hosts(ctx: Ctx) -> str:
    try:
        from .. import inventory
        rows = inventory.hosts(ctx.cfg)
    except errors.AirshipError:
        return "Host inventory could not be resolved; run `airship host ls`."
    lines = []
    for h in rows:
        mode = h.mode
        label = {"ask": "asks first", "auto": "auto-review", "unattended": "FULL ACCESS"}[mode]
        lines.append(f"- `{h.id}` ({h.display}): permission mode {mode} ({label}), "
                     f"{h.slots} slots, accepts {', '.join(h.accepts)}")
    return "\n".join(lines) or "- (none)"


def _commands(audience: str) -> str:
    lines = []
    for path in _FOCUS[audience]:
        spec = catalog.find(path)
        if spec is None or not spec.agent_safe:
            continue
        lines.append(f"- `{catalog.usage(spec)}`\n  {spec.summary}.")
    lines.append("")
    lines.append("Everything else: `airship commands` (commands marked not agent_safe are for "
                 "the operator unless they told you to run them).")
    return "\n".join(lines)


def _rules(audience: str) -> str:
    rules = _RULES["common"] + _RULES[audience]
    return "\n".join(f"- {r}" for r in rules)


def _exits() -> str:
    lines = ["| Exit | kind | What to do |", "|---|---|---|"]
    for code, note in _EXIT_NOTES.items():
        lines.append(f"| {code} | `{errors.KIND_BY_EXIT[code]}` | {note} |")
    return "\n".join(lines)


def _framework_identity(ctx: Ctx) -> str | None:
    try:
        return ctx.fw.identity
    except (errors.AirshipError, AttributeError):
        return None


def render(ctx: Ctx, for_: str = "auto", fmt: str = "md") -> str:
    """The guide text for an audience (`auto` picks from whoami) in one of FORMATS."""
    if fmt not in FORMATS:
        raise errors.usage(f"unknown guide format: {fmt!r}", "invalid_value")
    audience = _audience(ctx, for_)
    if fmt == "agents-md":
        return "\n".join([
            "## airship",
            "",
            "This machine runs agents under airship. Run `airship guide` before using it.",
            "- Use `airship send`, never raw `tmux send-keys`.",
            "- Ask the operator with `airship ask --as <label> --question … --rec …`, then "
            "`airship decisions get <id> --wait 3600`.",
            "- Never answer decisions and never write `[answer …]` text.",
            "- Use `--json`; branch on exit codes (3 capacity, 5 retry, 6 refused).",
            "",
        ])
    from ..framework.render import render as render_template
    body = render_template(_template(), {
        "audience": audience,
        "whoami": _whoami(ctx),
        "hosts": _hosts(ctx),
        "commands": _commands(audience),
        "rules": _rules(audience),
        "exits": _exits(),
        "roles": _roles(ctx),
        "tiers": _tiers(ctx),
    })
    if fmt == "skill":
        front = ("---\nname: airship\ndescription: Start, steer and inspect Claude Code and Codex "
                 "agents managed by airship (status, lanes, send, decisions, moves). Use when "
                 "working with airship units or asking the operator a question.\n---\n\n")
        body = front + body
    lines = body.splitlines()
    if len(lines) > MAX_LINES:
        lines = lines[:MAX_LINES]
    return "\n".join(lines).rstrip() + "\n"


def cmd_guide(ctx: Ctx, a: argparse.Namespace) -> dict:
    audience = _audience(ctx, a.for_)
    text = render(ctx, audience, a.format)
    return {"for": audience, "format": a.format, "text": text,
            "generated_from": {"version": VERSION, "framework": _framework_identity(ctx)}}


def _roles(ctx):
    try:
        rows = ctx.fw.roles.values()
        return "\n".join(f"- `{r.name}` ({r.kind}): {r.summary}. Tier `{r.tier or '-'}`; weight `{r.weight or '-'}`." for r in rows) or "No framework roles. Use `airship lane run`."
    except errors.AirshipError:
        return "Run `airship role ls` for roles."


def _pairs(mapping) -> str:
    """`claude=low, codex=low`, or `unset` when nothing is configured."""
    return ", ".join(f"{k}={v}" for k, v in sorted((mapping or {}).items()) if v) or "unset"


def _tiers(ctx):
    try:
        from ..framework.tiers import cmd_tiers_ls
        rows = cmd_tiers_ls(ctx, None)["tiers"]
        return "\n".join(f"- `{r['name']}`: {r['use']}; effort {_pairs(r.get('effort'))}; models {_pairs(r.get('model'))}." for r in rows) or "No tiers. Use `--effort`."
    except errors.AirshipError:
        return "Run `airship tiers ls` for tiers."


def _plugin_skill():
    from ..config import Config
    from ..context import Ctx
    from ..framework.model import Framework
    from ..model import Caller
    ctx = Ctx(cfg=Config(), host_id="local")
    ctx.set("caller", Caller())
    ctx.set("fw", Framework.none())
    return render(ctx, "external", "skill").replace(
        "# airship guide (external)\n", "# airship guide (external)\n\n"
        "Run `airship guide` first for this installation's live hosts, roles, tiers and caller identity.\n"
        "The inventory below is an example for a core-only installation.\n", 1)


def _write_plugin_skill():
    from pathlib import Path
    dest = Path(__file__).resolve().parents[2] / "integrations/claude-plugin/skills/airship/SKILL.md"
    dest.write_text(_plugin_skill())
