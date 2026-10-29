"""Dataclasses and constants shared by every module (00-architecture.md §6, §7 L0).

Every dataclass has `to_json()` and `from_json()`. `from_json` ignores unknown keys and fills
missing ones with defaults, so records written by newer versions still load (cli.md §2.3).
The runtime adapter types (`LaunchSpec`, `LaunchPlan`, `Observation`, `Blocked`) live here so
core and adapters share one definition; `runtimes/base.py` re-exports them.
"""

from __future__ import annotations

import dataclasses
import re
import types
import typing
from dataclasses import dataclass, field
from typing import Any, Callable, ClassVar

from . import SCHEMA

# ---------------------------------------------------------------------------------------------
# Constants

ROLES: tuple[str, ...] = ("orchestrator", "lane", "agent")
PROCESS_KINDS: tuple[str, ...] = ("session", "runner", "command")
ORIGINS: tuple[str, ...] = ("launched", "adopted", "moved")
ACTIVITIES: tuple[str, ...] = (
    "starting", "working", "needs_you", "asked", "idle", "shell", "running", "refreshing",
    "stopped", "done", "failed", "moving", "unknown",
)
PERMISSION_MODES: tuple[str, ...] = ("ask", "auto", "unattended")
PERMISSION_LABELS: dict[str, str] = {"ask": "Asks first", "auto": "Auto-review",
                                     "unattended": "Full Access"}
APPLY_MODES: tuple[str, ...] = ("next-restart", "idle", "now")
WEIGHTS: tuple[str, ...] = ("light", "heavy")
BLOCKED_KINDS: tuple[str, ...] = ("permission", "question", "bypass_confirm", "trust", "login",
                                  "picker")
CHECK_LEVELS: tuple[str, ...] = ("pass", "info", "warn", "wait", "fail")
DECISION_STATUSES: tuple[str, ...] = ("open", "answered", "moving", "delivery_unknown", "resolved")
DELIVERY_CHANNELS: tuple[str, ...] = ("send", "hook_stop", "hook_session_start", "tick", "poll")
WAIT_CONDITIONS: tuple[str, ...] = ("idle", "ready", "exited", "needs_you", "answered")

UNIT_NAME_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_-]{0,39}$")
HOST_ID_RE = re.compile(r"^[a-z0-9][a-z0-9-]{0,31}$")
ASK_LABEL_RE = re.compile(r"^[a-z0-9][a-z0-9_.-]{0,31}$")
DECISION_ID_RE = re.compile(r"^d-[0-9a-f]{12}$")
HISTORY_ID_RE = re.compile(r"^h-[0-9a-f]{12}$")
MOVE_ID_RE = re.compile(r"^mv-[0-9]{8}T[0-9]{6}-[A-Za-z0-9_-]{1,32}-[0-9a-f]{4}$")
PANE_ID_RE = re.compile(r"^%[0-9]+$")
# Text that could pass for core's answer relay; refused everywhere except the relay (cli.md §4.2).
FORGERY_RE = re.compile(r"(?i)\[\s*answer\b")

RESERVED_UNIT_NAMES: frozenset[str] = frozenset(
    "all auto local check ls show wait resume cancel rollback run stop reap".split())
RESERVED_HOST_IDS: frozenset[str] = frozenset({"all", "auto"})
IMPLICIT_HOST = "local"

# Ask field limits (cli.md §4.2).
ASK_LIMITS: dict[str, int] = {"question": 200, "rec": 600, "context": 400, "option": 200,
                              "options": 6}

# ---------------------------------------------------------------------------------------------
# JSON mapping


def _resolve_hints(cls: type) -> dict[str, Any]:
    cache = cls.__dict__.get("_hints_cache")
    if cache is None:
        cache = typing.get_type_hints(cls)  # each class's own module globals
        setattr(cls, "_hints_cache", cache)
    return cache


def _decode(tp: Any, value: Any) -> Any:
    if value is None:
        return None
    origin = typing.get_origin(tp)
    if origin in (typing.Union, types.UnionType):
        for arg in typing.get_args(tp):
            if arg is type(None):
                continue
            if dataclasses.is_dataclass(arg) and isinstance(value, dict):
                return _decode(arg, value)
        for arg in typing.get_args(tp):
            if arg is not type(None) and not dataclasses.is_dataclass(arg):
                return _decode(arg, value)
        return value
    if origin is list and isinstance(value, list):
        (arg,) = typing.get_args(tp) or (Any,)
        return [_decode(arg, v) for v in value]
    if origin is dict and isinstance(value, dict):
        args = typing.get_args(tp)
        arg = args[1] if len(args) == 2 else Any
        return {k: _decode(arg, v) for k, v in value.items()}
    if isinstance(tp, type) and dataclasses.is_dataclass(tp) and isinstance(value, dict):
        return tp.from_json(value)
    return value


def _encode(value: Any) -> Any:
    if dataclasses.is_dataclass(value) and not isinstance(value, type):
        return value.to_json()
    if isinstance(value, (list, tuple)):
        return [_encode(v) for v in value]
    if isinstance(value, dict):
        return {k: _encode(v) for k, v in value.items()}
    return value


class JsonMixin:
    """Generic `to_json`/`from_json` for the dataclasses below."""

    __slots__ = ()
    _json_skip: ClassVar[tuple[str, ...]] = ()

    def to_json(self) -> dict[str, Any]:
        out: dict[str, Any] = {}
        for f in dataclasses.fields(self):  # type: ignore[arg-type]
            if f.name in self._json_skip or f.name.startswith("_"):
                continue
            out[f.name] = _encode(getattr(self, f.name))
        return out

    @classmethod
    def from_json(cls, d: dict[str, Any] | None):
        d = d or {}
        hints = _resolve_hints(cls)
        kw = {}
        for f in dataclasses.fields(cls):  # type: ignore[arg-type]
            if f.name in d and f.init:
                kw[f.name] = _decode(hints.get(f.name, Any), d[f.name])
        return cls(**kw)


# ---------------------------------------------------------------------------------------------
# Units


@dataclass(slots=True)
class Caps(JsonMixin):
    """Capability flags; core reads only these, never role names (00-architecture.md §6.2)."""
    refresh: bool = False
    inbox: bool = False
    restart: bool = False
    oneshot: bool = False
    may_ask: bool = False

    ADDABLE: ClassVar[tuple[str, ...]] = ("refresh", "inbox", "restart")

    def with_added(self, names: list[str]) -> "Caps":
        """Caps plus `names` (from `--cap +inbox,+refresh`). `may_ask` follows `inbox`."""
        c = Caps(**{f.name: getattr(self, f.name) for f in dataclasses.fields(self)})
        for n in names:
            if n not in self.ADDABLE:
                raise ValueError(f"capability {n!r} cannot be added")
            setattr(c, n, True)
        if c.inbox and not c.oneshot:
            c.may_ask = True
        return c

    def public(self) -> dict[str, bool]:
        """The four flags shown in status (`may_ask` is implied by role and inbox)."""
        return {"refresh": self.refresh, "inbox": self.inbox, "restart": self.restart,
                "oneshot": self.oneshot}


ROLE_PRESETS: dict[str, Caps] = {
    "orchestrator": Caps(refresh=True, inbox=True, restart=True, oneshot=False, may_ask=True),
    "lane": Caps(refresh=False, inbox=False, restart=False, oneshot=True, may_ask=False),
    "agent": Caps(),
}

DEFAULT_PROCESS_KIND: dict[str, str] = {"orchestrator": "session", "lane": "runner",
                                        "agent": "session"}


@dataclass(slots=True)
class PaneRow(JsonMixin):
    """One row of `list-panes -a` on one server (managed or watched)."""
    server: str
    socket: str
    session: str
    window: int
    pane_id: str
    window_name: str = ""
    pane_pid: int | None = None
    pane_dead: bool = False
    dead_status: int | None = None
    command: str = ""
    start_command: str = ""
    cwd: str = ""
    title: str = ""
    active: bool = True
    width: int | None = None
    height: int | None = None
    tags: dict[str, str] = field(default_factory=dict)   # @airship_<k> options, without the prefix

    @property
    def target(self) -> str:
        return f"{self.session}:{self.window}"

    @property
    def unit(self) -> str | None:
        return self.tags.get("unit") or None


@dataclass(slots=True)
class PaneView(JsonMixin):
    """A pane plus a screen captured at most once per poll (runtimes.md §0 rule 6)."""
    row: PaneRow
    procs: list[dict] = field(default_factory=list)
    capture: Callable[..., str] | None = field(default=None, repr=False, compare=False)
    _screens: dict = field(default_factory=dict, repr=False, compare=False)

    _json_skip: ClassVar[tuple[str, ...]] = ("capture",)

    def screen(self, escapes: bool = False) -> str:
        """The pane's visible text (memoized per `escapes`). '' when nothing can be captured."""
        if escapes not in self._screens:
            text = ""
            if self.capture is not None and not self.row.pane_dead:
                try:
                    text = self.capture(self.row.pane_id, escapes=escapes) or ""
                except Exception:  # degrade, don't crash: an unreadable pane reads as empty
                    text = ""
            self._screens[escapes] = text
        return self._screens[escapes]

    def to_json(self) -> dict[str, Any]:
        out = {"row": self.row.to_json(), "procs": list(self.procs)}
        if False in self._screens:
            out["screen"] = self._screens[False]
        return out

    @classmethod
    def from_json(cls, d: dict[str, Any] | None):
        d = d or {}
        pv = cls(row=PaneRow.from_json(d.get("row") or {}), procs=list(d.get("procs") or []))
        if "screen" in d:
            pv._screens[False] = d["screen"]
        return pv


@dataclass(slots=True)
class Unit(JsonMixin):
    """A managed session (or adopted pane) as core sees it; built from state + tmux tags."""
    name: str
    host: str
    role: str = "agent"
    caps: Caps = field(default_factory=Caps)
    runtime: str | None = None
    kind: str = "session"
    origin: str = "launched"
    server: str = "airship"
    socket: str = ""
    target: str = ""
    pane_id: str | None = None
    pane_pid: int | None = None
    session_id: str | None = None
    model: str | None = None
    provider: str | None = None
    effort: str | None = None
    tier: str | None = None
    weight: str | None = None
    ctx_limit: int | None = None
    permission: str = "ask"
    dir: str = ""
    started: int | None = None
    parent: str | None = None
    auto: bool = True
    in_place: bool = False
    framework: str | None = None
    tags: dict[str, str] = field(default_factory=dict)

    @property
    def id(self) -> str:
        return f"{self.host}:{self.name}"


@dataclass(slots=True)
class UnitSpec(JsonMixin):
    """The resumable launch request (`units/<unit>/spec.json`). Built by `start` flags or
    `framework.roles.compile_role`; consumed by `core.units.start`."""
    name: str
    role: str = "agent"
    kind: str = "session"
    caps: Caps | None = None
    runtime: str | None = None
    host: str | None = None
    cwd: str | None = None
    cwd_strategy: str = "caller"           # caller | repo | worktree | none
    worktree: dict | None = None           # {base, branch, reuse, detach}
    prompt: str | None = None
    prompt_file: str | None = None
    tier: str | None = None
    model: str | None = None
    provider: str | None = None
    model_source: str | None = None
    effort: str | None = None
    ctx_limit: int | None = None
    ctx_limit_source: str | None = None
    weight: str | None = None
    permission: str | None = None          # requested; None = the host's mode
    tags: dict[str, str] = field(default_factory=dict)
    settings: dict[str, Any] = field(default_factory=dict)
    add_caps: list[str] = field(default_factory=list)
    resume_id: str | None = None
    parent: str | None = None
    argv: list[str] = field(default_factory=list)   # command units (`lane run -- argv`)
    run: str | None = None                 # runner executable (framework lanes)
    framework: str | None = None           # framework identity at launch
    framework_role: str | None = None
    on_move: str | None = None             # resume | restart | refuse
    brief: str | None = None
    allow: dict = field(default_factory=dict)
    context_snapshot: dict | None = None   # exact-session observation carried on resume


@dataclass(slots=True)
class LaunchSpec(JsonMixin):
    """What an adapter needs to build an argv (runtimes.md §2)."""
    unit: str
    role: str
    cwd: str
    unit_dir: str
    mode: str = "tui"                      # tui | exec
    model: str | None = None
    provider: dict | None = None
    effort: str | None = None
    ctx_limit: int | None = None
    permission: str = "ask"
    allow: list[str] = field(default_factory=list)
    brief: str | None = None
    prompt: str | None = None
    session_id: str | None = None
    resume_id: str | None = None
    hooks: bool = False
    skills_dir: str | None = None
    extra_dirs: list[str] = field(default_factory=list)
    env: dict[str, str] = field(default_factory=dict)


@dataclass(slots=True)
class LaunchPlan(JsonMixin):
    argv: list[str]
    env: dict[str, str] = field(default_factory=dict)
    files: dict[str, str] = field(default_factory=dict)
    stdin: str | None = None
    session_id: str | None = None
    notes: list[str] = field(default_factory=list)
    secret_env: dict[str, str] = field(default_factory=dict)


@dataclass(slots=True)
class Blocked(JsonMixin):
    kind: str                              # permission|question|trust|login|bypass_confirm|picker
    text: str = ""
    options: list[str] = field(default_factory=list)
    fingerprint: str = ""
    since: int | None = None
    source: str = "screen"                 # hook|session|screen


@dataclass(slots=True)
class Observation(JsonMixin):
    activity: str = "unknown"
    reason: str = ""
    since: int | None = None
    blocked: Blocked | None = None
    draft: str = ""
    turn_active: bool | None = None
    session_id: str | None = None
    transcript: str | None = None
    ctx_tokens: int | None = None
    last_message: str = ""
    model_seen: str | None = None


@dataclass(slots=True)
class Activity(JsonMixin):
    activity: str = "unknown"
    reason: str = ""
    since: int | None = None


# ---------------------------------------------------------------------------------------------
# Decisions, history, checks


@dataclass(slots=True)
class Decision(JsonMixin):
    id: str
    host: str
    asker: dict[str, Any] = field(default_factory=dict)  # {kind:unit,unit}|{kind:external,label,…}|{kind:core,label}
    created: int = 0
    status: str = "open"
    question: str = ""
    recommendation: str = ""
    options: list[str] = field(default_factory=list)
    context: str = ""
    answer: str | None = None
    answered: int | None = None
    answered_by: dict[str, Any] | None = None
    delivery: str = "pane"
    delivered: bool = False
    delivered_at: int | None = None
    delivered_via: str | None = None
    moving_from_status: str | None = None
    moving_to: str | None = None
    asker_live: bool | None = None
    age_s: int | None = None
    action: dict[str, Any] | None = None
    delivery_error: dict[str, Any] | None = None
    delivery_hint: str | None = None
    resolved_at: int | None = None
    delivery_attempt: dict[str, Any] | None = None
    delivery_pending: bool = False


@dataclass(slots=True)
class HistoryRecord(JsonMixin):
    id: str
    host: str
    name: str
    role: str = "agent"
    runtime: str | None = None
    cwd: str = ""
    session_id: str | None = None
    started: int | None = None
    closed: int | None = None
    exit: int | None = None
    last_line: str = ""
    model: str | None = None
    provider: str | None = None
    tags: dict[str, str] = field(default_factory=dict)
    origin: str = "launched"
    moved_to: str | None = None
    move_id: str | None = None
    adopted_as: str | None = None
    resumable: bool = False
    spec: dict[str, Any] | None = None


@dataclass(slots=True)
class Check(JsonMixin):
    """One check row, shared by doctor, host check, framework validate and move check."""
    id: str
    level: str
    title: str
    area: str = ""
    detail: str = ""
    remedy: str | None = None
    command: list[str] | None = None
    operator_only: bool = False
    leavable: bool = False


_VERDICT_ORDER = (("fail", "fail"), ("wait", "wait"), ("warn", "warn"))


def verdict(checks: list[Check]) -> str:
    """`fail` > `wait` > `warn` > `ok` (cli.md §9.1)."""
    levels = {c.level for c in checks}
    for level, v in _VERDICT_ORDER:
        if level in levels:
            return v
    return "ok"


@dataclass(slots=True)
class Report(JsonMixin):
    checks: list[Check] = field(default_factory=list)

    @property
    def verdict(self) -> str:
        return verdict(self.checks)

    def to_json(self) -> dict[str, Any]:
        return {"verdict": self.verdict, "checks": [c.to_json() for c in self.checks]}


# ---------------------------------------------------------------------------------------------
# Hosts, placement, callers


@dataclass(slots=True)
class Capacity(JsonMixin):
    slots: int = 2
    used: int = 0
    heavy_slots: int = 1
    heavy_used: int = 0
    reserved: int = 0
    accepts: list[str] = field(default_factory=lambda: list(ROLES))
    tags: list[str] = field(default_factory=list)
    min_free_pct: int = 10
    min_disk_gb: float = 5
    mem_free_pct: float | None = None
    disk_free_gb: float | None = None
    occupants: dict = field(default_factory=dict)


@dataclass(slots=True)
class Caller(JsonMixin):
    """Who is calling (cli.md §4.1). `kind` is `unit` (managed) or `external`."""
    kind: str = "external"
    host: str = IMPLICIT_HOST
    unit: str | None = None
    role: str | None = None
    caps: Caps | None = None
    server: str | None = None
    pane: str | None = None
    source: str = "none"                   # pane | ancestry | env | forwarded | none
    tty: str | None = None
    ssh_client: str | None = None
    client: str = "cli"                    # cli | app

    @property
    def managed(self) -> bool:
        return self.kind == "unit"


@dataclass(slots=True)
class HostConfig(JsonMixin):
    """One `hosts.<id>` inventory entry (config.md §4) with defaults applied."""
    id: str
    label: str | None = None
    ssh: str | None = None
    slots: int = 2
    heavy_slots: int = 1
    min_free_pct: int = 10
    min_disk_gb: float = 5
    accepts: list[str] = field(default_factory=lambda: list(ROLES))
    tags: list[str] = field(default_factory=list)
    evacuate_target: bool = True
    permissions: dict[str, Any] = field(default_factory=lambda: {"mode": "ask"})
    repos: dict[str, str] = field(default_factory=dict)
    worktree_root: str | None = None
    extra_path: list[str] = field(default_factory=list)
    python: str | None = None
    overlays: dict[str, Any] = field(default_factory=dict)  # models/context/tiers/notify/moves

    @property
    def display(self) -> str:
        return self.label or self.id

    @property
    def mode(self) -> str:
        m = (self.permissions or {}).get("mode", "ask")
        return m if m in PERMISSION_MODES else "ask"


# ---------------------------------------------------------------------------------------------
# Envelope


@dataclass(slots=True)
class Envelope(JsonMixin):
    """The stable result object (cli.md §2). `error` is present only when `ok` is false."""
    command: str
    host: str
    ok: bool = True
    data: Any = None
    error: dict[str, Any] | None = None
    warnings: list[dict[str, Any]] = field(default_factory=list)
    schema: str = SCHEMA

    @property
    def exit_code(self) -> int:
        if self.ok:
            return 0
        from .errors import EXIT  # same layer
        return EXIT.get((self.error or {}).get("kind", "internal"), 1)

    def to_json(self) -> dict[str, Any]:
        out: dict[str, Any] = {"schema": self.schema, "ok": self.ok, "command": self.command,
                               "host": self.host}
        if self.ok:
            out["data"] = _encode(self.data)
        else:
            out["error"] = dict(self.error or {})
            out["data"] = _encode(self.data)
        out["warnings"] = [dict(w) for w in self.warnings]
        return out
