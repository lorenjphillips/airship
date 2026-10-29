"""The single command table (cli.md §5, §7.2, §10).

argparse parsers, `help`, `commands --json`, `guide` and the generated `docs/cli.md` are all built
from `COMMANDS`. Every command, flag, `agent_safe` value, effect, output schema and exit list is
declared here and nowhere else.
"""

from __future__ import annotations

import argparse
import json
from dataclasses import dataclass, field
from importlib import resources
from typing import TYPE_CHECKING, Any, Iterable

from .. import FRAMEWORK_API, MOVE_API, SCHEMA, VERSION, errors, util

if TYPE_CHECKING:
    from ..context import Ctx

ARG_TYPES = ("string", "int", "bool", "target", "host", "duration", "tokens", "enum", "json",
             "path", "argv")
DYNAMIC_CHOICES = ("hosts", "units", "panes", "roles", "tiers", "runtimes", "models",
                   "decisions", "moves", "hosts+auto", "hosts+all", "hosts+auto+all")
EFFECTS = ("read", "write", "interactive")
SCOPES = ("local", "remote", "fanout", "controller", "auto")
HOST_FLAG_MODES = ("route", "param", "none")

# The schema documents `schema` serves and `output_schema` may name (cli.md §7.3).
SCHEMA_NAMES: tuple[str, ...] = (
    "envelope", "event", "error-codes", "status", "host", "unit", "other", "decision", "history",
    "blocked", "check", "models", "models-defaults", "tiers", "roles", "framework-describe",
    "move-report", "move-result", "move-show", "manifest", "config", "framework", "hook-events",
    "providers", "commands", "queue", "interrupt", "send", "unit-commands", "whoami", "audit", "transcript", "search", "host-setup", "usage", "sign-in", "mobile",
)

GROUPS: tuple[tuple[str, str], ...] = (
    ("discover", "Discover"), ("setup", "Setup"), ("models", "Models and frameworks"),
    ("read", "Read"), ("sessions", "Sessions"), ("lanes", "Lanes"), ("decide", "Decide"),
    ("move", "Move"), ("runner", "Runner (inside lane panes)"), ("internal", "Internal"),
)


@dataclass(slots=True)
class Arg:
    """One positional or flag. `flags == ()` means positional."""
    name: str
    flags: tuple[str, ...] = ()
    type: str = "string"
    required: bool = False
    repeatable: bool = False
    choices: tuple[str, ...] | None = None
    dynamic_choices: str | None = None
    help: str = ""
    default: Any = None
    metavar: str | None = None
    nargs: str | None = None               # positionals: "?", "*" or "+"
    group: str | None = None               # mutually exclusive group
    operator_only: bool = False            # passing it makes the call operator-only
    operator_only_values: tuple[str, ...] = ()   # ... or only these values (`--when now`)
    agent_safe: bool = True                # False: an agent should not pass it unprompted

    @property
    def positional(self) -> bool:
        return not self.flags

    def to_json(self) -> dict[str, Any]:
        d: dict[str, Any] = {
            "name": self.name, "flags": list(self.flags), "type": self.type,
            "required": self.required, "repeatable": self.repeatable, "help": self.help,
        }
        if self.choices is not None:
            d["choices"] = list(self.choices)
        if self.dynamic_choices:
            d["dynamic_choices"] = self.dynamic_choices
        if self.default is not None:
            d["default"] = self.default
        if self.group:
            d["group"] = self.group
        if self.operator_only:
            d["operator_only"] = True
        if self.operator_only_values:
            d["operator_only_values"] = list(self.operator_only_values)
        if not self.agent_safe:
            d["agent_safe"] = False
        return d


@dataclass(slots=True)
class CommandSpec:
    path: tuple[str, ...]
    summary: str
    args: tuple[Arg, ...]
    handler: str                           # "module:function"
    effects: str                           # read | write | interactive
    agent_safe: bool
    scope: str                             # local | remote | fanout | controller | auto
    streaming: bool | str = False          # True, or the flag that turns streaming on
    envelope: bool = True
    output_schema: str | None = None
    exits: tuple[int, ...] = (0,)
    internal: bool = False
    group: str = ""
    operator_only: bool = False            # always operator-only (refused for unit callers)
    operator_flag: bool = False            # external callers must pass --operator
    host_flag: str = "route"               # how the global --host is used
    dry_run: bool | None = None            # None: accepted exactly when effects != read
    defaults: dict[str, Any] = field(default_factory=dict)
    alias_of: tuple[str, ...] | None = None
    passthrough: bool = False              # unknown flags land in `a.extra` (role flags)
    reads_stdin: bool = False
    required_groups: tuple[str, ...] = ()  # mutually exclusive groups that need exactly one

    @property
    def name(self) -> str:
        return " ".join(self.path)

    @property
    def accepts_dry_run(self) -> bool:
        return self.dry_run if self.dry_run is not None else self.effects != "read"

    @property
    def operator_only_when(self) -> list[str]:
        out = []
        for a in self.args:
            flag = a.flags[0] if a.flags else a.name
            if a.operator_only:
                out.append(flag)
            for v in a.operator_only_values:
                out.append(f"{flag}={v}" if not v.startswith("!") else f"{flag}!={v[1:]}")
        return out

    def module_and_function(self) -> tuple[str, str]:
        mod, _, fn = self.handler.partition(":")
        return mod, fn


# ---------------------------------------------------------------------------------------------
# Construction helpers


def P(name: str, help: str = "", *, type: str = "string", required: bool = True,
      nargs: str | None = None, choices: Iterable[str] | None = None,
      dynamic: str | None = None, metavar: str | None = None) -> Arg:
    """A positional."""
    if nargs in ("?", "*"):
        required = False
    return Arg(name=name, type=type, required=required, nargs=nargs, help=help,
               choices=tuple(choices) if choices is not None else None, dynamic_choices=dynamic,
               metavar=metavar)


def F(flags: str, help: str = "", *, type: str = "string", name: str | None = None,
      required: bool = False, repeatable: bool = False, choices: Iterable[str] | None = None,
      dynamic: str | None = None, default: Any = None, metavar: str | None = None,
      group: str | None = None, operator_only: bool = False,
      operator_only_values: Iterable[str] = (), agent_safe: bool = True) -> Arg:
    """A flag; `flags` is space-separated (`"-q --quiet"`). `name` defaults from the long flag."""
    fl = tuple(flags.split())
    long = next((f for f in fl if f.startswith("--")), fl[0])
    dest = name or long.lstrip("-").replace("-", "_")
    if choices is not None and type == "string":
        type = "enum"
    return Arg(name=dest, flags=fl, type=type, required=required, repeatable=repeatable,
               choices=tuple(choices) if choices is not None else None, dynamic_choices=dynamic,
               default=default, metavar=metavar, help=help, group=group,
               operator_only=operator_only, operator_only_values=tuple(operator_only_values),
               agent_safe=agent_safe)


def B(flags: str, help: str = "", **kw: Any) -> Arg:
    """A boolean flag."""
    return F(flags, help, type="bool", **kw)


_group = ""
COMMANDS: list[CommandSpec] = []


def C(path: str, summary: str, args: Iterable[Arg], handler: str, *, effects: str = "read",
      agent_safe: bool = True, scope: str = "local", exits: Iterable[int] = (),
      output: str | None = None, **kw: Any) -> CommandSpec:
    spec = CommandSpec(path=tuple(path.split()), summary=summary, args=tuple(args),
                       handler=handler, effects=effects, agent_safe=agent_safe, scope=scope,
                       output_schema=output, exits=tuple(sorted({0, *exits})), group=_group, **kw)
    COMMANDS.append(spec)
    return spec


def group(name: str) -> None:
    global _group
    _group = name


# Shared argument sets ------------------------------------------------------------------------

TARGET = P("target", "[host:]name, or a pane ([host:]server:%pane)", type="target", dynamic="units")
UNIT_TARGET = P("target", "[host:]name", type="target", dynamic="units")
HOST_ID = P("id", "host id", type="host", dynamic="hosts")
OPERATOR = B("--operator", "confirm an operator action from an external caller")


def host_options() -> list[Arg]:
    return [
        F("--label", "display name (≤32 chars)", metavar="L"),
        # ASSUMED(Live in-place adoptees count: their workloads consume host resources; watched unadopted panes do not.)
        F("--slots", "max live units of all roles, including in-place adoptees; reservations also occupy slots", type="int", metavar="N"),
        F("--heavy-slots", "how many slots may be heavy", type="int", metavar="N"),
        F("--min-free-pct", "skip placement below this free memory %", type="int", metavar="N"),
        F("--min-disk-gb", "skip placement below this free disk", type="int", metavar="N"),
        F("--tags", "comma-separated host tags", metavar="a,b"),
        F("--accepts", "roles this host runs", metavar="orchestrator,lane,agent"),
        F("--evacuate-target", "whether evacuate may move units here", choices=("on", "off")),
        F("--extra-path", "dirs prepended to PATH on this host", metavar="DIR,…"),
    ]


PERM_ALL = ("ask", "auto", "unattended")
APPLY = ("next-restart", "idle", "now")
RUNTIMES_PUBLIC = ("claude", "codex")
ROLE_BASE = ("orchestrator", "lane", "agent")

# ---------------------------------------------------------------------------------------------
# Discover

group("discover")
C("guide", "Agent-facing guide to airship, rendered for the caller", [
    F("--for", "audience (auto picks from whoami)", name="for_",
      choices=("auto", "external", "orchestrator", "lane"), default="auto"),
    F("--format", "output format", choices=("md", "skill", "agents-md"), default="md"),
], "airship.cli.guide:cmd_guide", output="commands")
C("commands", "The command catalog (machine-readable with --json)", [
    B("--all", "include runner and internal commands"),
], "airship.cli.catalog:cmd_commands", output="commands")
C("unit-commands", "Commands and skills available to a unit on its host", [
    P("target", "unit target", type="target", dynamic="units"),
    B("--refresh", "reload runtime command metadata instead of the 30-second cache"),
], "airship.core.commands:cmd_commands", scope="remote", exits=(3, 4, 7, 9), output="unit-commands")
C("help", "Help for one command", [
    P("command", "command path, e.g. `move check`", nargs="*"),
], "airship.cli.catalog:cmd_help", output="commands")
C("schema", "JSON Schemas for envelopes and outputs", [
    P("name", "schema name (omit to list)", nargs="?", choices=SCHEMA_NAMES),
    B("--raw", "print the bare schema document with no envelope"),
], "airship.cli.catalog:cmd_schema", output="commands")
C("whoami", "Who is calling, and what that caller may do", [],
  "airship.core.policy:cmd_whoami", output="whoami")
C("version", "Version, schema and API levels of this host", [],
  "airship.cli.main:cmd_version", scope="remote", exits=(7,), output="host")
C("doctor", "Check this host (and the mesh) for problems", [
    B("--mesh", "check every host reaches every other"),
    B("--canary", "start a throwaway stub unit end to end"),
    B("--live", "with --canary: use the real runtimes"),
    B("--repair", "rebuild missing state from tmux tags", agent_safe=False),
    B("--strict", "treat warnings as failures"),
], "airship.install.doctor:cmd_doctor", scope="fanout", exits=(6, 7, 8), output="check")

# ---------------------------------------------------------------------------------------------
# Setup

group("setup")
C("init", "Set up airship on this host (home, frameworks, scheduler, tmux service)", [
    F("--framework", "default | none | PATH", default="default", metavar="default|none|PATH"),
    F("--permissions", "permission mode for this host", choices=PERM_ALL, default="ask",
      operator_only_values=("!ask",)),
    B("--unattended", "Full Access (= --permissions unattended)", operator_only=True),
    F("--confirm", "typed confirmation phrase for a looser mode", metavar="PHRASE"),
    B("--no-scheduler", "skip the scheduler and tmux service (CI, containers); a later init keeps that choice"),
    B("--scheduler", "install the scheduler and tmux service even though an earlier init skipped them"),
    B("--host-mode", "worker maintenance: preserve pushed settings (used by host deploy and installer)"),
], "airship.install.init:cmd_init", effects="write", agent_safe=False, exits=(6, 13, 14))
C("uninstall", "Remove airship from this host (refused from inside a unit)", [
    B("--keep-data", "keep config, decisions, history, worktrees and audit"),
    B("--stop-units", "stop and archive live units first"),
], "airship.install.uninstall:cmd_uninstall", effects="write", agent_safe=False,
  scope="fanout", exits=(6, 7, 8, 13), operator_only=True)
C("tour", "Throwaway walkthrough and live smoke test", [
    F("--runtime", "runtime for the tour units", choices=("stub", "claude", "codex"),
      default="stub"),
    B("--keep", "keep the tour units afterwards"),
], "airship.install.tour:cmd_tour", effects="write", streaming=True, exits=(3, 4, 5, 6, 7))
C("host setup-prompt", "Render a self-contained agent brief for connecting a machine", [
    P("target", "optional machine name or address hint", nargs="?"),
    F("--runtime", "setup assistant", choices=("claude", "codex"), default="claude"),
], "airship.install.host_setup:cmd_host_setup_prompt", host_flag="none", output="host-setup")
C("host propose", "Check a connection and request operator approval to add it", [
    P("id", "new host id"),
    F("--ssh", "existing SSH config alias", required=True, metavar="ALIAS"),
    F("--note", "context for the user", metavar="TEXT"),
    F("--as", "external asker label", name="as_", metavar="LABEL"),
], "airship.install.host_setup:cmd_host_propose", effects="write", scope="controller", host_flag="none",
  exits=(6, 7), output="decision")
C("host approve", "Approve a machine proposal, deploy and return health to its agent", [
    P("id", "machine proposal decision id"), OPERATOR,
], "airship.install.host_setup:cmd_host_approve", effects="write", agent_safe=False,
  operator_only=True, operator_flag=True, scope="controller", host_flag="none", exits=(4, 5, 6, 7, 8))
C("host add", "Add a host to the inventory and deploy to it", [
    HOST_ID,
    F("--ssh", "ssh alias from ~/.ssh/config", required=True, metavar="ALIAS"),
    *host_options(),
    F("--permissions", "permission mode for the new host", choices=PERM_ALL,
      operator_only_values=("!ask",)),
    F("--confirm", "typed confirmation phrase for a looser mode", metavar="PHRASE"),
    B("--no-deploy", "only write the inventory entry"),
], "airship.install.hosts:cmd_host_add", effects="write", agent_safe=False, operator_only=True, exits=(6, 7, 13))
C("host ls", "List hosts (config only, no ssh)", [],
  "airship.install.hosts:cmd_host_ls", output="host")
C("host show", "One host: config, permissions, affected units, audit tail", [HOST_ID],
  "airship.install.hosts:cmd_host_show", exits=(4,), output="host")
C("host check", "Reachability, Python, tmux, runtimes, scheduler, version skew", [
    P("id", "host id", type="host", nargs="?", dynamic="hosts"),
    B("--all", "check every host", name="all_hosts"),
    F("--ssh", "check an alias before adding it (read-only)", metavar="ALIAS"),
], "airship.install.hosts:cmd_host_check", exits=(4, 6, 7), output="check")
C("host deploy", "Install or update airship on a host", [
    P("id", "host id, or `all`", type="host", dynamic="hosts+all"),
], "airship.install.hosts:cmd_host_deploy", effects="write", agent_safe=False, operator_only=True, exits=(4, 7, 8, 13))
C("host set", "Change host options or its permission mode", [
    HOST_ID,
    *host_options(),
    F("--permissions", "new permission mode", choices=PERM_ALL, group="perm", operator_only=True),
    F("--unattended", "alias: on = Full Access (--permissions unattended), off = Asks first (--permissions ask)", choices=("on", "off"), group="perm",
      operator_only=True),
    F("--confirm", "typed confirmation phrase when loosening", metavar="PHRASE"),
    F("--apply", "when running units pick up a mode change", choices=APPLY),
], "airship.install.hosts:cmd_host_set", effects="write", agent_safe=False, exits=(4, 6, 8))
C("host permissions", "Permission mode of every host", [],
  "airship.core.permissions:cmd_host_permissions", output="host")
C("host rm", "Remove a host from the inventory", [
    HOST_ID,
    B("--force", "forget it even with live units (never stops them)"),
    B("--uninstall", "run uninstall on that host first"),
], "airship.install.hosts:cmd_host_rm", effects="write", agent_safe=False, exits=(4, 6, 7))
C("config get", "Read config (one key, or all)", [
    P("key", "dotted key", nargs="?"),
    B("--resolved", "apply defaults and the --host overlay"),
    B("--raw", "the file as is (works even when it doesn't validate)"),
], "airship.config:cmd_config_get", exits=(4,), output="config", host_flag="param")
C("config set", "Set a config key and push host.json", [
    P("key", "dotted key"), P("value", "JSON when it parses, else a string"),
], "airship.config:cmd_config_set", effects="write", agent_safe=False, exits=(4, 6, 8),
  output="config", host_flag="param")
C("config unset", "Remove a config key", [P("key", "dotted key")],
  "airship.config:cmd_config_unset", effects="write", agent_safe=False, exits=(4, 6, 8),
  output="config", host_flag="param")
C("config push", "Push host.json to hosts (applies hand edits)", [],
  "airship.config:cmd_config_push", effects="write", agent_safe=False, exits=(4, 6, 8),
  output="config", host_flag="param")
C("config validate", "Validate config.json", [],
  "airship.config:cmd_config_validate", output="config")
C("repo ls", "Repos and whether their .airship executables may run here", [],
  "airship.core.policy:cmd_repo_ls", output="config")
C("repo trust", "Allow a repo's .airship executables to run on this host", [
    P("dir", "repo directory", type="path"), OPERATOR,
], "airship.core.policy:cmd_repo_trust", effects="write", agent_safe=False, exits=(4, 6),
  operator_only=True, operator_flag=True)
C("repo untrust", "Stop trusting a repo's .airship executables", [
    P("dir", "repo directory", type="path"),
], "airship.core.policy:cmd_repo_untrust", effects="write", agent_safe=False, exits=(4,))
C("skill install", "Install the generated airship skill", [
    B("--claude", "for Claude Code", group="target"),
    B("--codex", "for Codex", group="target"),
    B("--print", "print it instead", name="print_", group="target"),
], "airship.install.skill:cmd_skill_install", effects="write", agent_safe=False,
  required_groups=("target",))
C("server status", "The managed tmux server", [],
  "airship.host.server:cmd_server_status", output="host")
C("server ensure", "Start the managed tmux server if needed", [],
  "airship.host.server:cmd_server_ensure", effects="write")
C("server rehost", "Change what hosts the managed tmux server", [
    P("owner", "who hosts the server", choices=("app", "launchd", "systemd", "cli")),
    F("--app", "with `app`: the Airship.app bundle to use instead of the Applications folders", type="path", metavar="PATH"),
], "airship.host.server:cmd_server_rehost", effects="write", agent_safe=False, exits=(6,), output="host")
C("mobile serve", "Serve the mobile companion through a trusted HTTPS proxy (foreground)", [
    F("--https-origin", "trusted HTTPS origin (no path)", required=True, metavar="URL"),
    F("--port", "loopback HTTP port", type="int", default=8765, metavar="N"),
    OPERATOR,
], "airship.cli.mobile:cmd_mobile_serve", effects="write", agent_safe=False,
  operator_only=True, operator_flag=True, host_flag="none", exits=(6, 7), streaming=True, output="mobile")

# ---------------------------------------------------------------------------------------------
# Models and frameworks

group("models")
C("runtimes ls", "Installed runtimes, versions, logins and capabilities", [],
  "airship.runtimes:cmd_runtimes_ls", scope="remote", exits=(7,), output="models")
C("runtimes sign-in-status", "Check native sign-in and the current attempt on a host", [
    P("runtime", "runtime", dynamic="runtimes"),
], "airship.runtimes.setup:cmd_sign_in_status", scope="remote", exits=(7,), output="sign-in")
C("runtimes sign-in", "Start or repeat native account sign-in on a host, or update its active attempt", [
    P("runtime", "runtime", dynamic="runtimes"),
    F("--attempt", "attempt returned by sign-in; required with --code or --cancel", metavar="ID"),
    F("--code", "browser return code; sent only to the native login process", metavar="CODE", group="operation"),
    B("--cancel", "cancel the specified attempt", group="operation"),
], "airship.runtimes.setup:cmd_sign_in", effects="write", agent_safe=False, scope="remote",
  exits=(4, 5, 6, 7), output="sign-in")
C("_sign-in", "Drive one native sign-in attempt without recording native output", [
    P("runtime", "runtime", dynamic="runtimes"), P("attempt", "attempt id"),
], "airship.runtimes.setup:cmd__sign_in", effects="write", agent_safe=False, internal=True)
C("models ls", "Model roster per runtime per host", [
    F("--runtime", "only this runtime", choices=RUNTIMES_PUBLIC),
    B("--all", "include hidden entries"),
    B("--refresh", "bypass the 10-minute roster cache"),
], "airship.core.models:cmd_models_ls", scope="fanout", exits=(7, 8), output="models",
  defaults={"aggregate_fields": ("hosts",)})
C("models defaults", "Effective model, effort and ctx limit per runtime × role", [],
  "airship.core.models:cmd_models_defaults", scope="remote", exits=(7,), output="models-defaults")
C("models use", "Set the default model for a runtime (role, tier or host)", [
    P("runtime", "runtime", choices=RUNTIMES_PUBLIC),
    P("model", "model id, or `default` to inherit the next configured value", dynamic="models"),
    F("--role", "which role default", choices=("default", *ROLE_BASE), default="default"),
    F("--tier", "write the tier's model instead", dynamic="tiers", metavar="T"),
    F("--effort", "also set the effort", metavar="E"),
    F("--provider", "custom provider id"),
], "airship.core.models:cmd_models_use", effects="write", agent_safe=False,
  exits=(4, 6, 8, 14), output="models-defaults", host_flag="param")
C("models ctx", "Set the context limit for a runtime", [
    P("runtime", "runtime", choices=RUNTIMES_PUBLIC),
    P("limit", "tokens (350k), a share (70%), or auto", type="tokens", metavar="N|PCT|auto"),
], "airship.core.models:cmd_models_ctx", effects="write", agent_safe=False, exits=(4, 6, 8),
  output="models-defaults", host_flag="param")
C("providers add", "Configure an OpenAI-compatible endpoint", [
    P("id"), F("--name", required=True), F("--base-url", required=True),
    F("--wire-api", choices=("chat", "responses"), default="responses"),
    F("--header", "nonsecret header NAME=VALUE", repeatable=True),
    F("--model", "manual model id", repeatable=True), B("--stdin", "read API key from stdin"),
], "airship.core.providers:cmd_providers_add", effects="write", scope="controller", host_flag="param",
  agent_safe=False, operator_only=True, reads_stdin=True, exits=(4, 6, 7, 8), output="providers")
C("providers ls", "Configured providers and host key availability", [],
  "airship.core.providers:cmd_providers_ls", scope="remote", exits=(7,), output="providers")
C("providers rm", "Remove a provider and its key on the selected host", [P("id")],
  "airship.core.providers:cmd_providers_rm", effects="write", scope="controller", host_flag="param",
  agent_safe=False, operator_only=True, exits=(4, 6, 7, 8), output="providers")
C("providers key", "Store or remove a host-local API key", [P("id"),
    B("--stdin", "read key from stdin", group="key"), B("--remove", group="key")],
  "airship.core.providers:cmd_providers_key", effects="write", scope="remote", agent_safe=False,
  operator_only=True, reads_stdin=True, required_groups=("key",), exits=(6, 7), output="providers")
C("providers test", "Test the connection with one GET models request", [P("id")],
  "airship.core.providers:cmd_providers_test", scope="remote", agent_safe=False, exits=(4, 6, 7), output="providers")
C("providers models", "List manual and fetched provider models", [P("id"), B("--refresh", "fetch GET models now")],
  "airship.core.providers:cmd_providers_models", effects="write", scope="remote", exits=(4, 6, 7), output="providers")
C("_provider-exec", "Execute the unit saved provider launch", [P("id"), F("--key", "saved runner step"), P("argv", type="argv", nargs="*")],
  "airship.core.providers:cmd__provider_exec", effects="interactive", scope="local", internal=True,
  envelope=False, host_flag="none", dry_run=False, exits=(6,))
C("tiers ls", "The framework's tiers with resolved models", [],
  "airship.framework.tiers:cmd_tiers_ls", output="tiers")
C("role ls", "The framework's roles", [], "airship.framework.roles:cmd_role_ls", output="roles")
C("framework ls", "Available frameworks", [],
  "airship.framework.loader:cmd_framework_ls", output="framework")
C("framework show", "A framework's README, blocks and provenance", [
    P("name", "framework name or path", nargs="?"),
    B("--resolved", "the merged framework.json with $from provenance"),
    F("--render", "preview the launch brief for this role without running hooks", metavar="ROLE"),
    F("--block", "only this block (roles.<name>, brief.<id>, tiers, …)", metavar="B"),
], "airship.core.units:cmd_framework_show", scope="remote", exits=(4, 7, 14), output="framework")
C("framework describe", "Roles, tiers, settings and ticks (the app and guide feed)", [],
  "airship.framework.loader:cmd_framework_describe", output="framework-describe")
C("framework use", "Switch the active framework", [
    P("name", "framework name or path", metavar="NAME|PATH"),
], "airship.framework.loader:cmd_framework_use", effects="write", agent_safe=False,
  exits=(4, 6, 8, 14), output="framework", host_flag="param")
C("framework new", "Scaffold a child framework", [
    P("name", "new framework name"),
    F("--extends", "parent framework", default="default", metavar="NAME"),
    F("--block", "copy this block from the parent", repeatable=True, metavar="B"),
], "airship.framework.loader:cmd_framework_new", effects="write", agent_safe=False,
  exits=(4, 6, 14), output="framework")
C("framework eject", "Flatten the framework chain into one standalone directory", [
    P("name", "framework to eject (default: active)", nargs="?"),
    F("--to", "target directory", type="path", metavar="DIR"),
    B("--use", "switch to the ejected framework"),
], "airship.framework.loader:cmd_framework_eject", effects="write", agent_safe=False,
  exits=(4, 6, 14), output="framework")
C("framework diff", "Changes against the parent or the ejected-from framework", [
    P("name", "framework name", nargs="?"),
], "airship.framework.loader:cmd_framework_diff", exits=(4, 14), output="framework")
C("framework validate", "Validate a framework", [
    P("name", "framework name or path", nargs="?", metavar="NAME|PATH"),
    B("--deep", "also run every hook in dry-run mode"),
    B("--strict", "unknown keys become errors"),
], "airship.framework.loader:cmd_framework_validate", scope="fanout", exits=(4, 7, 8, 14),
  output="check")
C("framework settings", "Get or set framework settings", [
    P("key", "dotted setting key", nargs="?"),
    P("value", "new value (setting is a write)", nargs="?"),
], "airship.framework.loader:cmd_framework_settings", exits=(4, 6, 8, 14), output="config", agent_safe=False,
  dry_run=True)

# ---------------------------------------------------------------------------------------------
# Read

group("read")
C("usage", "Local plan limits and retained session token spend", [],
  "airship.core.usage:cmd_usage", scope="fanout", exits=(7, 8), output="usage",
  defaults={"aggregate_fields": ("hosts",)})
C("status", "Full view of every host", [
    B("--brief", "only capacity and metrics (no screen captures)"),
    B("--watch", "stream status events until killed"),
    F("--interval", "seconds between --watch frames (min 2)", type="duration", default=5,
      metavar="S"),
], "airship.core.status:cmd_status", scope="fanout", streaming="--watch", exits=(7, 8),
  output="status")
C("ls", "Flat unit list across hosts", [
    F("--role", "only this role", choices=ROLE_BASE),
    F("--parent", "only units launched by this unit", dynamic="units", metavar="UNIT"),
    B("--other", "include panes airship doesn't manage"),
    B("--dead", "only dead and stopped units"),
], "airship.core.status:cmd_ls", scope="fanout", exits=(7, 8), output="unit")
C("show", "One unit in full, including observed exit status", [UNIT_TARGET],
  "airship.core.units:cmd_show", scope="remote", exits=(4, 7, 9), output="unit")
C("peek", "The tail of a unit's screen", [
    TARGET,
    F("--lines", "lines to return (max 2000)", type="int", default=40, metavar="N"),
    B("--escapes", "keep SGR escape sequences"),
], "airship.core.units:cmd_peek", scope="remote", exits=(4, 7, 9), output="unit")
C("transcript", "Structured conversation events for a unit", [
    UNIT_TARGET,
    F("--tail", "last N events", type="int", default=200, metavar="N"),
    F("--before", "page before this opaque cursor", metavar="CURSOR"),
    B("--follow", "follow file growth until stdin closes or the session changes"),
    F("--session", "read a retained session id", metavar="SESSION_ID"),
    F("--around", "context centered on this event", metavar="EVENT_ID"),
    F("--full", "one event with untruncated text and diff", metavar="EVENT_ID"),
], "airship.core.transcript:cmd_transcript", scope="remote", streaming="--follow",
  reads_stdin=True, exits=(4, 7, 9), output="transcript")
C("search", "Search retained conversation history, newest first", [
    P("query", "literal case-insensitive substring"),
    P("target", "unit name or host:unit (omit for all units)", nargs="?"),
    F("--limit", "results per page (1–100)", type="int", default=30, metavar="N"),
    F("--before", "continue this query with an opaque cursor", metavar="CURSOR"),
], "airship.core.search:cmd_search", scope="fanout", host_flag="param", exits=(4, 5, 7, 8), output="search")
C("wait", "Block until a unit reaches a condition", [
    UNIT_TARGET,
    F("--until", "condition", required=True,
      choices=("idle", "ready", "exited", "needs_you", "answered")),
    F("--timeout", "seconds", type="duration", default=600, metavar="S"),
], "airship.core.units:cmd_wait", scope="remote", streaming=True, exits=(4, 5, 7, 9),
  output="unit")
C("history ls", "Closed sessions, newest first", [
    F("--limit", "how many", type="int", default=60, metavar="N"),
    F("--name", "only this unit name", metavar="NAME"),
], "airship.core.history:cmd_history_ls", scope="fanout", exits=(7, 8), output="history",
  defaults={"aggregate_fields": ("records",)})
C("decisions ls", "The decisions inbox", [
    F("--status", "which decisions (open includes uncertain deliveries)", choices=("open", "answered", "delivery_unknown", "resolved", "all"), default="open"),
    F("--asker", "only this asker (unit or --as label)", metavar="A"),
], "airship.core.decisions:cmd_decisions_ls", scope="fanout", exits=(7, 8), output="decision",
  defaults={"aggregate_fields": ("decisions",)})
C("decisions get", "One decision (with --wait: poll until answered)", [
    P("id", "decision id", dynamic="decisions"),
    F("--wait", "poll every 2 s up to S seconds", type="duration", metavar="S"),
], "airship.core.decisions:cmd_decisions_get", scope="remote", exits=(4, 5, 7, 9),
  output="decision")
C("decisions resolve", "Close an uncertain answer after checking Terminal; sends no input", [
    P("id", "decision id", dynamic="decisions"),
    OPERATOR,
], "airship.core.decisions:cmd_decisions_resolve", effects="write", agent_safe=False,
  scope="remote", exits=(4, 5, 6, 7, 9), output="decision", operator_only=True, operator_flag=True)
C("dialog", "Read a unit's blocking dialog, or (operator) choose an option", [
    TARGET,
    F("--choose", "choose highlighted option N once (operator only)", type="int", metavar="N", operator_only=True),
    F("--fingerprint", "the dialog fingerprint the choice was made for", metavar="F"),
    OPERATOR,
], "airship.core.delivery:cmd_dialog", agent_safe=False, scope="remote",
  exits=(4, 5, 6, 7, 9), output="blocked", operator_flag=True, dry_run=True)

# ---------------------------------------------------------------------------------------------
# Sessions

group("sessions")
START_MODEL = [
    F("--tier", "framework tier", dynamic="tiers", metavar="T"),
    F("--provider", "custom provider id", metavar="ID"),
    F("--model", "model id", dynamic="models", metavar="M"),
    F("--effort", "effort level", metavar="E"),
    F("--ctx-limit", "refresh/compact point (350k, 70%)", type="tokens", metavar="N|PCT"),
]
# ASSUMED(Start stays local by default for every role; cross-host placement requires explicit --host auto.)
C("start", "Start a managed unit in its own tmux session (default host: local; use --host auto for placement)", [
    P("name", "unit name (omitted: role template or role-N)", nargs="?"),
    B("--idle", "wait at the runtime prompt without a framework kickoff", group="prompt"),
    F("--role", "orchestrator | lane | agent | a framework role", default="agent",
      dynamic="roles", metavar="ROLE"),
    F("--runtime", "agent runtime", dynamic="runtimes", metavar="claude|codex"),
    F("--cwd", "working directory on the target host", type="path", metavar="DIR"),
    B("--worktree", "new git worktree under $AIRSHIP_HOME/worktrees"),
    # ASSUMED(--allow-shared-worktree explicitly opts into a live unit-owned directory.)
    B("--allow-shared-worktree", "allow a directory inside a live unit-owned worktree"),
    F("--base", "worktree base ref (default: the remote's default branch)", metavar="REF"),
    F("--branch", "worktree branch name", metavar="B"),
    F("--prompt", "first message", metavar="T", group="prompt"),
    F("--prompt-file", "first message from a file", type="path", metavar="F", group="prompt"),
    *START_MODEL,
    F("--weight", "placement weight", choices=("light", "heavy")),
    F("--permissions", "stricter than the host only", choices=("ask", "auto")),
    F("--tag", "framework tag k=v", repeatable=True, metavar="k=v"),
    F("--cap", "add capabilities to an agent (+inbox,+refresh,+restart)", metavar="+cap,…"),
    F("--set", "framework setting for this unit", repeatable=True, metavar="key=value"),
    F("--resume", "start on an existing session id", metavar="SID"),
], "airship.core.units:cmd_start", effects="write", scope="auto", exits=(3, 4, 6, 7, 14),
  output="unit")
C("adopt", "Bring a hand-started Claude or Codex pane under management", [
    P("pane", "[host:]server:%pane", type="target", dynamic="panes"),
    F("--as", "unit name", name="as_", metavar="NAME"),
    F("--role", "role after adopting", choices=("agent", "orchestrator"), default="agent"),
    B("--in-place", "tag the pane where it is (default for agent)", group="mode"),
    B("--reparent", "resume the same session on the airship server", group="mode"),
    F("--wait", "reparent: wait up to S seconds for readiness (max 14400)", type="duration",
      metavar="S"),
    B("--force", "reparent without waiting (loses the turn in flight)"),
], "airship.core.adopt:cmd_adopt", effects="write", scope="remote", streaming="--wait",
  exits=(4, 5, 6, 7, 9), output="unit")
C("release", "Undo an in-place adopt (nothing is killed)", [UNIT_TARGET],
  "airship.core.adopt:cmd_release", effects="write", scope="remote", exits=(4, 6, 7, 9))
C("send", "Type a message into a unit through the ready gate", [
    TARGET,
    F("--text", "message text", metavar="T", group="input"),
    F("--file", "message from a file (- = stdin)", type="path", metavar="F", group="input"),
    B("--stdin", "message from stdin", group="input"),
    F("--attach", "local file to upload and reference (20 MiB each, 50 MiB total, 10 files)", type="path", repeatable=True, metavar="PATH"),
    F("--attach-range", "local text file and inclusive line range PATH:START:END", repeatable=True, metavar="REF"),
    F("--attachment", "already staged host descriptor as JSON; validated on the unit host", repeatable=True, metavar="JSON"),
    B("--queue", "if not ready, deliver at the next ready point"),
    B("--draft", "type without Return through the ready gate; cannot be queued"),
], "airship.core.delivery:cmd_send", effects="write", scope="remote", exits=(4, 5, 6, 7, 9),
  reads_stdin=True, required_groups=("input",), output="send")
C("interrupt", "Interrupt the current turn, keeping the session", [UNIT_TARGET],
  "airship.core.delivery:cmd_interrupt", effects="write", scope="remote", exits=(4, 5, 6, 7, 9), output="interrupt")
C("queue ls", "List pending and recently delivered messages", [UNIT_TARGET],
  "airship.core.queue:cmd_queue", scope="remote", exits=(4, 6, 7, 9), output="queue", defaults={"action": "ls"})
for _action in ("cancel", "edit", "reorder"):
    C("queue " + _action, _action.capitalize() + " queued messages at a known revision", [
        UNIT_TARGET,
        P("message_ids", "all pending ids in the new order", nargs="+") if _action == "reorder" else P("message_id", "queued message id"),
        F("--revision", "queue revision returned by queue ls", type="int", required=True),
        *([F("--text", "replacement message text", required=True)] if _action == "edit" else []),
    ], "airship.core.queue:cmd_queue", effects="write", scope="remote", exits=(4, 5, 6, 7, 9), output="queue", defaults={"action": _action})
C("upload", "Copy local files to a host and print their paths there", [
    P("files", "local files or directories", type="path", nargs="+", metavar="file"),
], "airship.core.uploads:cmd_upload", effects="write", scope="controller", exits=(4, 6, 7, 9),
  host_flag="param")
C("attach", "Attach a terminal to a unit or pane (the only interactive command)", [
    TARGET,
    B("--nest", "attach inside another tmux (TMUX unset)"),
    B("--shell", "open a plain login shell in the managed unit working directory"),
], "airship.core.units:cmd_attach", effects="interactive", agent_safe=False, scope="remote",
  envelope=False, exits=(4, 6, 7, 9), dry_run=True)
C("stop", "Kill a unit's process tree (the unit stays; restart resumes it)", [TARGET],
  "airship.core.units:cmd_stop", effects="write", scope="remote", exits=(4, 5, 6, 7, 9))
C("restart", "Respawn a unit on the same session id", [
    TARGET,
    F("--message", "send this once ready", metavar="T"),
    B("--fresh", "start a new session instead"),
], "airship.core.units:cmd_restart", effects="write", scope="remote", exits=(4, 5, 6, 7, 9))
C("refresh", "Request a context refresh now", [
    TARGET, B("--queue", "if the gate is closed, refresh at the next ready point"),
], "airship.core.refresh:cmd_refresh", effects="write", scope="remote", exits=(4, 5, 6, 7, 9))
C("close", "Archive a unit to history and remove it", [TARGET],
  "airship.core.units:cmd_close", effects="write", scope="remote", exits=(4, 5, 6, 7, 9),
  output="history")
C("rename", "Rename a unit", [TARGET, P("new", "new unit name")],
  "airship.core.units:cmd_rename", effects="write", scope="remote", exits=(4, 5, 6, 7, 9),
  output="unit")
C("auto", "Turn tick nudges and restarts on or off for a unit", [
    TARGET, P("state", "on or off", choices=("on", "off")),
], "airship.core.units:cmd_auto", effects="write", scope="remote", exits=(4, 6, 7, 9))
C("set", "Change model, effort or ctx limit of a running unit", [
    TARGET,
    F("--provider", "custom provider id", metavar="ID"),
    F("--model", "model id", dynamic="models", metavar="M"),
    F("--effort", "effort level", metavar="E"),
    F("--ctx-limit", "refresh/compact point", type="tokens", metavar="N|PCT"),
    F("--apply", "when to restart for the change", choices=APPLY, default="idle"),
], "airship.core.units:cmd_set", effects="write", scope="remote", exits=(4, 5, 6, 7, 9))
C("history resume", "Start a new unit on an archived session", [
    P("id", "history id"),
    F("--as", "unit name (default: the original name)", name="as_", metavar="NAME"),
], "airship.core.history:cmd_history_resume", effects="write", scope="remote",
  exits=(3, 4, 6, 7), output="unit")
C("history forget", "Delete a history record", [P("id", "history id")],
  "airship.core.history:cmd_history_forget", effects="write", exits=(4,))
C("reap", "Close finished oneshot units and dead agent panes into history", [
    F("--role", "only this role", choices=ROLE_BASE),
], "airship.core.history:cmd_reap", effects="write", scope="fanout", exits=(7, 8),
  defaults={"aggregate_fields": ("reaped", "skipped")})

# ---------------------------------------------------------------------------------------------
# Lanes

group("lanes")
C("lane", "Start a framework role as a lane", [
    P("role", "framework role", dynamic="roles"),
    P("ref", "the role's reference (issue, PR, text)", nargs="?"),
    F("--tier", "framework tier", dynamic="tiers", metavar="T"),
    F("--weight", "placement weight", choices=("light", "heavy")),
    F("--runtime", "agent runtime", dynamic="runtimes", metavar="claude|codex"),
    F("--provider", "custom provider id", metavar="ID"),
    F("--model", "model id", dynamic="models", metavar="M"),
    F("--effort", "effort level", metavar="E"),
    F("--permissions", "stricter than the host only", choices=("ask", "auto")),
    F("--set", "framework setting for this lane", repeatable=True, metavar="k=v"),
    F("--prompt", "extra task text", metavar="T"),
    F("--name", "override the role's name template", metavar="NAME"),
], "airship.framework.roles:cmd_lane", effects="write", scope="auto", exits=(3, 4, 6, 7, 14),
  output="unit", passthrough=True)
C("lane run", "Run a plain command as a oneshot lane", [
    P("name", "unit name"),
    F("--weight", "placement weight", choices=("light", "heavy")),
    F("--tag", "framework tag k=v", repeatable=True, metavar="k=v"),
    F("--cwd", "working directory", type="path", metavar="D", group="cwd"),
    B("--worktree", "new git worktree", group="cwd"),
    F("--base", "worktree base ref", metavar="REF"),
    P("argv", "command to run, after --", type="argv", nargs="*"),
], "airship.core.units:cmd_lane_run", effects="write", scope="auto", exits=(3, 4, 6, 7),
  output="unit")
C("lane ls", "List lanes (= ls --role lane)", [],
  "airship.core.status:cmd_ls", scope="fanout", exits=(7, 8), output="unit",
  defaults={"role": "lane", "parent": None, "other": False, "dead": False}, alias_of=("ls",))
C("lane stop", "Stop a lane (= stop)", [UNIT_TARGET],
  "airship.core.units:cmd_stop", effects="write", scope="remote", exits=(4, 5, 6, 7, 9),
  alias_of=("stop",))
C("lane reap", "Reap finished lanes (= reap --role lane)", [],
  "airship.core.history:cmd_reap", effects="write", scope="fanout", exits=(7, 8),
  defaults={"role": "lane", "aggregate_fields": ("reaped", "skipped")}, alias_of=("reap",))

# ---------------------------------------------------------------------------------------------
# Decide

group("decide")
C("ask", "File a decision for the operator", [
    F("--question", "the question (≤200 chars)", required=True, metavar="Q"),
    F("--rec", "your recommendation, correct if accepted verbatim (≤600)", required=True,
      metavar="R"),
    F("--option", "an answer option (≤6, each ≤200)", repeatable=True, metavar="O"),
    F("--context", "context for the operator (≤400)", metavar="C"),
    F("--as", "asker label for outside callers", name="as_", metavar="LABEL"),
], "airship.core.decisions:cmd_ask", effects="write", exits=(6,), output="decision")
C("answer", "Answer a decision (operator only; delivered verbatim)", [
    P("id", "decision id", nargs="?", dynamic="decisions"),
    F("--text", "the answer text", metavar="T", group="answer"),
    B("--accept", "accept the recommendation verbatim", group="answer"),
    F("--choose", "choose option N verbatim", type="int", metavar="N", group="answer"),
    B("--accept-all", "accept every open recommendation (or --ids / --asker)", group="answer"),
    F("--ids", "with --accept-all: only these ids", metavar="ID,…"),
    F("--asker", "with --accept-all: only this asker", metavar="A"),
    OPERATOR,
], "airship.core.decisions:cmd_answer", effects="write", agent_safe=False, scope="remote",
  exits=(4, 5, 6, 7, 8, 9), output="decision", operator_only=True, operator_flag=True)

# ---------------------------------------------------------------------------------------------
# Move

group("move")
MOVE_WHEN = F("--when", "idle: wait for the next idle point; now: interrupt",
              choices=("idle", "now"), default="idle")
C("move", "Move a running unit to another host", [
    TARGET,
    F("--to", "destination host, or auto", required=True, dynamic="hosts+auto", metavar="HOST|auto"),
    MOVE_WHEN,
    B("--after-blockers", "wait for declared blockers instead of failing"),
    F("--leave", "turn these leavable fails into warns", metavar="ID[,ID]"),
    F("--carry", "session strategy", choices=("auto", "resume", "handoff"), default="auto"),
    F("--model", "model on the destination", dynamic="models", metavar="M"),
    F("--effort", "effort on the destination", metavar="E"),
    F("--ctx-limit", "ctx limit on the destination", type="tokens", metavar="N"),
    F("--rename", "destination name when taken", metavar="NEW"),
    F("--note", "added to the resume prompt", metavar="TEXT"),
    B("--strict", "every warn becomes a fail"),
    B("--detach", "return at once with {move_id, log}"),
], "airship.moves.driver:cmd_move", effects="write", scope="controller", streaming=True,
  exits=(3, 4, 5, 6, 7, 9, 10, 11, 12, 13), output="move-result", host_flag="none")
C("move check", "Read-only move preflight", [
    TARGET,
    F("--to", "destination", required=True, dynamic="hosts+auto+all", metavar="HOST|auto|all"),
    F("--when", "idle or now", choices=("idle", "now"), default="idle"),
    F("--leave", "turn these leavable fails into warns", metavar="ID,…"),
    B("--fresh", "ignore cached facts"),
], "airship.moves.driver:cmd_move_check", scope="controller", exits=(4, 6, 7, 9),
  output="move-report", host_flag="none")
C("move ls", "Active, attention and recent moves", [
    B("--active", "only active moves", group="which"),
    B("--attention", "only moves that need attention", group="which"),
    B("--recent", "add the last 7 days", group="which"),
], "airship.moves.driver:cmd_move_ls", scope="fanout", exits=(7, 8), output="move-show",
  defaults={"aggregate_fields": ("moves",)})
C("move show", "One move: records, report, events, recovery commands", [
    P("id", "move id", dynamic="moves"),
], "airship.moves.driver:cmd_move_show", exits=(4, 7), output="move-show")
C("move wait", "Follow a move until terminal; exits with its terminal code", [
    P("id", "move id", dynamic="moves"),
    F("--timeout", "seconds (timeout exits 13)", type="duration", metavar="S"),
], "airship.moves.driver:cmd_move_wait", streaming=True,
  exits=(3, 4, 5, 6, 7, 10, 11, 12, 13), output="move-result")
C("move resume", "Continue or finish a move (idempotent)", [
    P("id", "move id", dynamic="moves"),
    B("--take-over", "override a stale driver lease"),
], "airship.moves.driver:cmd_move_resume", effects="write", scope="controller",
  exits=(4, 7, 10, 11, 12, 13), output="move-result", host_flag="none")
C("move cancel", "Cancel a move before freeze", [P("id", "move id", dynamic="moves")],
  "airship.moves.driver:cmd_move_cancel", effects="write", exits=(4, 6), output="move-result")
C("move rollback", "Roll a move back to its source", [
    P("id", "move id", dynamic="moves"),
    F("--dest-down", "the destination is known dead (operator only)", dynamic="hosts",
      metavar="HOST", operator_only=True),
    OPERATOR,
], "airship.moves.driver:cmd_move_rollback", effects="write", agent_safe=False,
  exits=(4, 6, 7, 10, 11, 13), output="move-result", operator_flag=True)
C("evacuate", "Move every movable unit off a host", [
    P("source", "host to empty", type="host", dynamic="hosts", metavar="host"),
    F("--to", "destination hosts, or auto", metavar="h1,h2|auto", default="auto"),
    F("--when", "idle, or now (operator only)", choices=("idle", "now"), default="idle",
      operator_only_values=("now",)),
    F("--only", "only these units", metavar="a,b"),
    B("--include-orchestrators", "also move orchestrators"),
    B("--after-blockers", "wait for declared blockers instead of failing"),
    F("--parallel", "moves in flight per destination", type="int", metavar="N"),
    OPERATOR,
], "airship.moves.evacuate:cmd_evacuate", effects="write", agent_safe=False,
  scope="controller", streaming=True, exits=(3, 4, 6, 7, 8, 11, 12), output="move-result",
  operator_flag=True, host_flag="none")

# ---------------------------------------------------------------------------------------------
# Runner

group("runner")
C("exec", "Run one headless agent turn (framework runners only)", [
    F("--key", "resumable step key", metavar="K"),
    F("--prompt-file", "prompt from a file", type="path", metavar="F", group="prompt"),
    F("--prompt", "prompt text", metavar="T", group="prompt"),
    F("--access", "read or write", choices=("read", "write")),
    F("--runtime", "agent runtime", dynamic="runtimes", metavar="R"),
    F("--provider", "custom provider id", metavar="ID"),
    F("--model", "model id", dynamic="models", metavar="M"),
    F("--effort", "effort level", metavar="E"),
    F("--last-message", "write the final message here", type="path", metavar="F"),
    B("--again", "re-run a finished key"),
], "airship.core.oneshot:cmd_exec", effects="write", agent_safe=False, exits=(4, 5, 6, 7),
  host_flag="none", required_groups=("prompt",))

# ---------------------------------------------------------------------------------------------
# Internal (hidden from help; listed by `commands --all`)

group("internal")
I = dict(internal=True, host_flag="none")
C("hook", "Runtime hook or statusline entry (native stdin and stdout)", [
    P("runtime", "runtime", choices=("claude", "stub")),
    P("event", "native event name"),
    F("--statusline-command", "original statusline shell command (StatusLine only)", metavar="COMMAND"),
], "airship.core.hooks:cmd_hook", effects="write", envelope=False, reads_stdin=True, **I)
C("tick", "One health tick", [B("--fast", "the 60-second fast tick")],
  "airship.core.tick:cmd_tick", effects="write", **I)
C("_clear", "Clear watcher for one unit", [P("unit", "unit name")],
  "airship.core.refresh:cmd__clear", effects="write", **I)
C("_finish", "Record a oneshot unit's finish", [P("unit", "unit name")],
  "airship.core.units:cmd__finish", effects="write", **I)
C("_rehydrate", "Rebuild dependencies in a workspace", [P("dir", "workspace root", type="path")],
  "airship.moves.deps:cmd__rehydrate", effects="write", **I)
C("_host apply", "Apply host.json pushed on stdin", [],
  "airship.config:cmd__host_apply", effects="write", reads_stdin=True,
  agent_safe=False, exits=(6,), **I)
C("_upload", "Extract an upload tar stream from stdin into uploads/", [],
  "airship.core.uploads:cmd__upload", effects="write", reads_stdin=True, exits=(6,), **I)
_MOVE_OPS = ("check-source", "check-dest", "reserve", "export", "send", "recv", "prepare",
             "fence", "commit", "release", "finalize", "abort", "rollback", "cancel", "show",
             "units", "gc")
for _op in _MOVE_OPS:
    C(f"_move {_op}", f"Move host op: {_op}", [
        P("id", "move id", nargs="?" if _op in ("units", "gc") else None,
          required=_op not in ("units", "gc")),
        P("rest", "op arguments", nargs="*"),
    ], "airship.moves.hostops:cmd__move", effects="read" if _op in ("show", "units") else "write",
      envelope=_op != "send", reads_stdin=_op != "send", defaults={"op": _op}, **I)
C("_stub-tui", "The scripted fake TUI (stub runtime; --emulate for test fakes)", [
    F("--emulate", "imitate a real CLI", choices=("claude", "codex")),
], "airship.runtimes.stub.tui:cmd_stub_tui", effects="interactive", envelope=False,
  passthrough=True, **I)

del I, _op

GLOBAL_FLAGS: tuple[Arg, ...] = (
    B("--json", "JSON envelope on stdout"),
    F("--host", "where to run: a host id, auto (placement) or all (fan-out)", type="host",
      dynamic="hosts+auto+all", metavar="ID|auto|all"),
    B("--dry-run", "validate and plan; change nothing (write commands)"),
    B("-q --quiet", "text mode: only the essential line"),
    B("-v --verbose", "text mode: include passing checks, sources and timings"),
    B("-V --version", "print the version and exit (alias of `airship version`)"),
)

_BY_PATH: dict[tuple[str, ...], CommandSpec] = {c.path: c for c in COMMANDS}
_FIRST_WORDS: set[str] = {c.path[0] for c in COMMANDS}

# ---------------------------------------------------------------------------------------------
# Lookup


def find(path: str | Iterable[str]) -> CommandSpec | None:
    """The command for a path (`"move check"` or `["move", "check"]`), or None."""
    key = tuple(path.split()) if isinstance(path, str) else tuple(path)
    return _BY_PATH.get(key)


def match(argv: list[str]) -> tuple[CommandSpec | None, list[str]]:
    """The longest command path at the start of `argv` → (spec, remaining argv)."""
    words: list[str] = []
    for tok in argv[:3]:
        if tok.startswith("-"):
            break
        words.append(tok)
    for n in range(len(words), 0, -1):
        spec = _BY_PATH.get(tuple(words[:n]))
        if spec is not None:
            return spec, argv[n:]
    return None, argv


def public(include_all: bool = False) -> list[CommandSpec]:
    """Commands listed by `commands` (with `include_all`: also runner and internal)."""
    if include_all:
        return list(COMMANDS)
    return [c for c in COMMANDS if not c.internal and c.group != "runner"]


# ---------------------------------------------------------------------------------------------
# argparse


def _duration(value: str) -> float:
    """argparse type for `duration` flags: `90`, `90s`, `5m`, `2h` → seconds (a usage error otherwise)."""
    try:
        return util.parse_duration(value)
    except errors.AirshipError as exc:
        raise argparse.ArgumentTypeError(exc.message) from None


class _Parser(argparse.ArgumentParser):
    """argparse that raises instead of printing and exiting (nothing prompts, nothing exits)."""

    def error(self, message: str):  # type: ignore[override]
        raise errors.usage(f"{self.prog}: {message}", "bad_args",
                           hint=f"airship help {self.prog.removeprefix('airship ')}".rstrip())

    def exit(self, status: int = 0, message: str | None = None):  # type: ignore[override]
        raise errors.usage(message or f"{self.prog}: invalid arguments", "bad_args")


def _metavar(a: Arg) -> str:
    if a.metavar:
        return a.metavar
    if a.choices:
        return "|".join(a.choices)
    return a.name.upper().rstrip("_") if a.flags else a.name


def _add_arg(p: argparse.ArgumentParser | argparse._MutuallyExclusiveGroup, a: Arg) -> None:
    kw: dict[str, Any] = {"help": a.help.replace("%", "%%")}
    if a.positional:
        if a.type == "argv":
            return  # everything after `--`; cli/main.py splits it off before parsing
        if a.nargs:
            kw["nargs"] = a.nargs
        if a.choices and a.nargs not in ("*",):
            kw["choices"] = list(a.choices)
        if a.default is not None:
            kw["default"] = a.default
        kw["metavar"] = _metavar(a)
        p.add_argument(a.name, **kw)
        return
    kw["dest"] = a.name
    if a.type == "bool":
        kw["action"] = "store_true"
        kw["default"] = bool(a.default) if a.default is not None else False
    else:
        if a.repeatable:
            kw["action"] = "append"
        if a.type == "int":
            kw["type"] = int
        elif a.type == "duration":
            kw["type"] = _duration
        if a.choices:
            kw["choices"] = list(a.choices)
        if a.default is not None and not a.repeatable:
            kw["default"] = a.default
        if a.required:
            kw["required"] = True
        kw["metavar"] = _metavar(a)
    p.add_argument(*a.flags, **kw)


def _add_globals(p: argparse.ArgumentParser) -> None:
    for a in GLOBAL_FLAGS:
        _add_arg(p, a)
    p.add_argument("-h", "--help", action="store_true", dest="help_", help="show help")


def build_parser(spec: CommandSpec | None = None) -> argparse.ArgumentParser:
    """With `spec`: the parser for one command. Without: the full tree (help and doc generation)."""
    if spec is not None:
        p = _Parser(prog="airship " + spec.name, description=spec.summary.replace("%", "%%"),
                    add_help=False,
                    allow_abbrev=False)
        groups: dict[str, Any] = {}
        for a in spec.args:
            if a.group:
                g = groups.get(a.group)
                if g is None:
                    g = groups[a.group] = p.add_mutually_exclusive_group(
                        required=a.group in spec.required_groups)
                _add_arg(g, a)
            else:
                _add_arg(p, a)
        _add_globals(p)
        return p
    root = _Parser(prog="airship", description="Control plane for Claude Code and Codex agents "
                                               "in tmux.", add_help=False, allow_abbrev=False)
    _add_globals(root)
    subs = root.add_subparsers(dest="command", metavar="COMMAND")
    tree: dict[tuple[str, ...], Any] = {}

    def node(path: tuple[str, ...]):
        if path in tree:
            return tree[path]
        parent = subs if len(path) == 1 else node(path[:-1])[1]
        spec_ = _BY_PATH.get(path)
        help_ = None if (spec_ and spec_.internal) else (spec_.summary if spec_ else "")
        kw = {"help": help_} if help_ is not None else {}
        sp = parent.add_parser(path[-1], add_help=False, **kw)
        tree[path] = [sp, None]
        return tree[path]

    for c in COMMANDS:
        for i in range(1, len(c.path)):
            n = node(c.path[:i])
            if n[1] is None:
                n[1] = n[0].add_subparsers(dest="sub_" + "_".join(c.path[:i]), metavar="SUBCOMMAND")
        sp = node(c.path)[0]
        for a in c.args:
            _add_arg(sp, a)
    return root


def usage(spec: CommandSpec) -> str:
    """`airship move check <target> --to HOST|auto|all [--when idle|now] …`."""
    parts = ["airship", *spec.path]
    seen_groups: dict[str, list[str]] = {}
    order: list[Any] = []
    for a in spec.args:
        if a.positional:
            tok = f"<{a.metavar or a.name}>" if a.type != "argv" else "-- ARGV…"
            if a.nargs == "+":
                tok += "…"
            if not a.required and a.type != "argv":
                tok = f"[{tok}]" + ("…" if a.nargs == "*" else "")
            order.append(tok)
            continue
        flag = a.flags[-1] if a.flags[-1].startswith("--") else a.flags[0]
        tok = flag if a.type == "bool" else f"{flag} {_metavar(a)}"
        if a.group:
            if a.group not in seen_groups:
                seen_groups[a.group] = []
                order.append(("group", a.group))
            seen_groups[a.group].append(tok)
            continue
        if not a.required:
            tok = f"[{tok}]" + ("..." if a.repeatable else "")
        order.append(tok)
    for item in order:
        if isinstance(item, tuple):
            alts = seen_groups[item[1]]
            required = item[1] in spec.required_groups
            joined = " | ".join(alts)
            parts.append(f"({joined})" if required else f"[{joined}]")
        else:
            parts.append(item)
    return " ".join(parts)


# ---------------------------------------------------------------------------------------------
# JSON documents


def _expand_dynamic(name: str, ctx: Ctx | None) -> list[str] | None:
    """Live values for a `dynamic_choices` name, or None when unavailable."""
    try:
        if name == "runtimes":
            from .. import runtimes
            return runtimes.names(include_stub=runtimes.stub_enabled())
        if ctx is not None:
            if name == "roles":
                return list(ctx.fw.roles)
            if name == "tiers":
                return list(ctx.fw.tiers.levels)
            if name == "units":
                from ..core import units
                return [u.id for u in units.list_units()]
            if name == "panes":
                from ..host import tmux
                return [p.server + ":" + p.pane_id for srv in [tmux.managed(ctx.cfg), *tmux.watched(ctx.cfg)] for p in srv.panes()]
            if name == "decisions":
                from ..core import decisions
                return [d.id for d in decisions.open_()]
            if name == "moves":
                from ..moves import api
                return [r["id"] for r in api.host_moves(ctx)]
            if name == "models":
                from ..core import models
                return [m["id"] for h in models.cmd_models_ls(ctx, argparse.Namespace(refresh=False, runtime=None, all=False))["hosts"]
                        for rt in h["runtimes"].values() for m in rt.get("models", [])]
        if name.startswith("hosts"):
            if ctx is None:
                return None
            from .. import inventory
            ids = [h.id for h in inventory.hosts(ctx.cfg)]
            return ids + [x for x in name.split("+")[1:]]
    except (errors.AirshipError, ImportError, AttributeError):
        return None
    return None


def entry_json(spec: CommandSpec, ctx: Ctx | None = None, *, expand: bool = False) -> dict[str, Any]:
    args = []
    for a in spec.args:
        d = a.to_json()
        if expand and a.dynamic_choices:
            live = _expand_dynamic(a.dynamic_choices, ctx)
            if live is not None:
                d["choices"] = live
        args.append(d)
    return {
        "path": list(spec.path),
        "usage": usage(spec),
        "summary": spec.summary,
        "group": spec.group,
        "args": args,
        "effects": spec.effects,
        "agent_safe": spec.agent_safe,
        "operator_only": spec.operator_only,
        "operator_only_when": spec.operator_only_when,
        "operator_flag": spec.operator_flag,
        "scope": spec.scope,
        "streaming": spec.streaming,
        "envelope": spec.envelope,
        "output_schema": spec.output_schema,
        "exits": list(spec.exits),
        "internal": spec.internal,
        "dry_run": spec.accepts_dry_run,
        "alias_of": list(spec.alias_of) if spec.alias_of else None,
        "required_groups": list(spec.required_groups),
    }


def to_json(ctx: Ctx | None = None, *, include_all: bool = False, expand: bool = True) -> dict[str, Any]:
    """The `commands --json` document (cli.md §7.2)."""
    document = {
        "version": VERSION,
        "schema": SCHEMA,
        "framework_api": FRAMEWORK_API,
        "move_api": MOVE_API,
        "global_flags": [a.to_json() for a in GLOBAL_FLAGS],
        "groups": [{"name": n, "title": t} for n, t in GROUPS],
        "commands": [entry_json(c, ctx, expand=False) for c in public(include_all)],
    }
    if expand:
        choices = {}
        for arg in [*document["global_flags"], *(a for c in document["commands"] for a in c["args"])]:
            name = arg.get("dynamic_choices")
            if not name:
                continue
            if name not in choices:
                choices[name] = _expand_dynamic(name, ctx)
            if choices[name] is not None:
                arg["choices"] = list(choices[name])
        start = next((c for c in document["commands"] if c["path"] == ["start"]), None)
        if start:
            role = next(a for a in start["args"] if a["name"] == "role")
            role["choices"] = list(dict.fromkeys([*ROLE_BASE, *role.get("choices", [])]))
    return document


# ---------------------------------------------------------------------------------------------
# Schemas (airship/data/schemas/*.json)


def schema_names() -> list[str]:
    return list(SCHEMA_NAMES)


def load_schema(name: str) -> dict[str, Any]:
    """One schema document; usage `invalid_value` for an unknown name."""
    if name not in SCHEMA_NAMES:
        raise errors.usage(f"unknown schema: {name!r}", "invalid_value",
                           hint="airship schema (lists every name)")
    text = resources.files("airship.data").joinpath("schemas", f"{name}.json").read_text("utf-8")
    return json.loads(text)


# ---------------------------------------------------------------------------------------------
# Handlers


def cmd_commands(ctx: Ctx, a: argparse.Namespace) -> dict:
    return to_json(ctx, include_all=bool(a.all))


def cmd_help(ctx: Ctx, a: argparse.Namespace) -> dict:
    words = list(a.command or [])
    if not words:
        return {"commands": [{"path": list(c.path), "summary": c.summary, "group": c.group,
                              "usage": usage(c)} for c in public()],
                "global_flags": [x.to_json() for x in GLOBAL_FLAGS]}
    spec, rest = match(words)
    if spec is None or rest:
        raise errors.usage(f"unknown command: {' '.join(words)}", "bad_args",
                           hint="airship commands")
    return {"command": entry_json(spec, ctx, expand=False)}


def cmd_schema(ctx: Ctx, a: argparse.Namespace) -> dict:
    if not a.name:
        return {"schemas": schema_names()}
    doc = load_schema(a.name)
    if a.raw:
        ctx.raw_output = doc
    return doc


def _markdown() -> str:
    lines = ["# airship CLI", "", "Generated from `airship/cli/catalog.py`. Regenerate with:", "", "```sh", "python3.12 -c 'from airship.cli.catalog import _write_docs; _write_docs()'", "```", "", "Every command accepts `--json`. Commands never prompt; `attach` is interactive.", "",
             "Fan-out retains useful data from answered failures. Doctor and framework validation merge all answered checks, prefix them with the host, and return the worst verdict (exit 6 or 14 for failed checks). Exit 8 means a host's command could not complete; only transport failures are unreachable. Status errors retain their actual cause, and an answered collection failure has `reachable:true` with a non-null `error`.", "",
             "## Global flags", "", "| Flag | Meaning |", "|---|---|"]
    for arg in GLOBAL_FLAGS:
        lines.append("| `" + ", ".join(arg.flags) + "` | " + arg.help.replace("|", "\\|") + " |")
    for group_name, title in GROUPS:
        specs = [c for c in public(True) if c.group == group_name]
        if not specs:
            continue
        lines += ["", "## " + title, ""]
        for spec in specs:
            lines += ["### `" + spec.name + "`", "", spec.summary + ".", "", "```text", usage(spec), "```", "", f"Effects: {spec.effects}. Agent safe: {'yes' if spec.agent_safe else 'no'}. Scope: {spec.scope}.", "", "Exits: " + ", ".join(str(x) for x in sorted({1, 2, *spec.exits})) + "."]
            host = "unsupported" if spec.host_flag == "none" else "host id"
            if spec.scope == "fanout" or spec.path in (("config", "push"), ("framework", "use")):
                host += " or all"
            if spec.scope == "auto":
                host += " or auto"
            lines += ["", f"`--host`: {host}. `--dry-run`: {'accepted' if spec.accepts_dry_run else 'unsupported'}."]
            if spec.operator_only or spec.operator_only_when:
                condition = "always" if spec.operator_only else ", ".join(spec.operator_only_when)
                lines += ["", f"Operator only: {condition}."]
            if spec.output_schema:
                key = "data_" + "_".join(spec.path)
                doc = load_schema(spec.output_schema)
                if key in doc.get("$defs", {}):
                    lines += ["", f"JSON schema: `airship schema {spec.output_schema}`; data reference `#/$defs/{key}`."]
                else:
                    lines += ["", f"Related JSON schema: `airship schema {spec.output_schema}`."]
            if spec.args:
                lines += ["", "| Argument | Meaning |", "|---|---|"]
                for arg in spec.args:
                    name = arg.name if arg.positional else ", ".join(arg.flags)
                    lines.append("| `" + name + "` | " + arg.help.replace("|", "\\|") + " |")
    return "\n".join(lines) + "\n"


def _write_docs() -> None:
    from pathlib import Path
    root = Path(__file__).resolve().parents[2]
    (root / "docs/cli.md").write_text(_markdown())
