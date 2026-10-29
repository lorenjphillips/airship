"""Framework data model (frameworks.md §4): one resolved `framework.json` chain.

These are plain data holders built by `framework/loader.py` after merging the chain, config
overrides and the repo overlay. Each resolved entry may carry provenance (`$from`, the identity
of the framework that declared it) and `base_dir` (the declaring framework's directory, against
which its relative paths resolve; the provenance rule in frameworks.md §3.1).
"""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any

from ..model import JsonMixin

API = 1
NAME_RE = r"^[a-z][a-z0-9-]{0,31}$"
RESERVED_NAMES = ("default", "none")
BLOCKS = ("roles", "brief", "tiers", "refresh", "ticks", "status", "move", "skills")
ROLE_KINDS = ("lane", "orchestrator")
REF_TYPES = ("issue", "pr", "text", "none")
FLAG_TYPES = ("bool", "string", "int", "list")
SETTING_TYPES = ("string", "int", "number", "bool", "list", "enum")
REQUIRES_UNATTENDED = ("no", "recommended", "required")
ON_MOVE = ("resume", "restart", "refuse")
HOOKS = ("describe", "role.resolve", "refresh.busy", "tick.check", "status.collect",
         "move.preflight", "move.rehydrate")
# Core verbs a role name may not shadow (`lane run|ls|stop|reap`).
LANE_VERBS = ("run", "ls", "stop", "reap")


@dataclass(slots=True)
class Provenance(JsonMixin):
    """Where a resolved entry came from."""
    source: str = "builtin"          # builtin | user | path | config | repo | core
    identity: str | None = None      # name@version (+digest) of the declaring framework
    base_dir: str | None = None      # directory relative paths resolve against


@dataclass(slots=True)
class RoleRef(JsonMixin):
    type: str = "none"               # issue | pr | text | none
    pattern: str | None = None
    help: str = ""


@dataclass(slots=True)
class RoleFlag(JsonMixin):
    name: str
    type: str = "bool"               # bool | string | int | list
    help: str = ""
    default: Any = None


@dataclass(slots=True)
class RoleDef(JsonMixin):
    name: str
    kind: str = "lane"               # lane | orchestrator
    summary: str = ""
    ref: RoleRef = field(default_factory=RoleRef)
    flags: list[RoleFlag] = field(default_factory=list)
    name_template: str | None = None  # `name` in framework.json
    runtime: str | None = None       # claude | codex | none | null (user default)
    tier: str | None = None
    provider: str | None = None
    model: str | None = None
    weight: str | None = None
    needs: dict[str, Any] = field(default_factory=dict)     # {host_tags: []}
    cwd: dict[str, Any] = field(default_factory=dict)       # {strategy, base, branch, reuse, detach}
    resolve: str | None = None       # role.resolve executable
    run: str | None = None           # runner (lanes)
    prompt: str | None = None        # template path
    kickoff: str | None = None       # orchestrators: first-message template
    on_move: str | None = None       # resume | restart | refuse
    vars: dict[str, Any] = field(default_factory=dict)
    permissions: dict[str, Any] = field(default_factory=dict)  # {requires_unattended, allow{access,bash,write_dirs}}
    provenance: Provenance = field(default_factory=Provenance)

    @property
    def requires_unattended(self) -> str:
        v = (self.permissions or {}).get("requires_unattended", "no")
        return v if v in REQUIRES_UNATTENDED else "no"


@dataclass(slots=True)
class BriefSection(JsonMixin):
    id: str
    file: str
    for_: list[str] = field(default_factory=list)   # `for` in framework.json
    when: str | None = None
    provenance: Provenance = field(default_factory=Provenance)


@dataclass(slots=True)
class TierLevel(JsonMixin):
    name: str
    use: str = ""
    effort: dict[str, str] = field(default_factory=dict)       # runtime | "*" -> effort
    model: dict[str, str | None] = field(default_factory=dict) # user/custom frameworks only
    provenance: Provenance = field(default_factory=Provenance)


@dataclass(slots=True)
class TierTable(JsonMixin):
    default: str | None = None
    order: list[str] = field(default_factory=list)
    levels: dict[str, TierLevel] = field(default_factory=dict)

    def get(self, name: str) -> TierLevel | None:
        return self.levels.get(name)


@dataclass(slots=True)
class RefreshPolicy(JsonMixin):
    """Refresh texts and timings; core has a built-in value for every field (works under none)."""
    handoff_path: str = "{{unit.unit_dir}}/handoff.md"
    request: str | None = None       # template path; None = core's built-in text
    resume: str | None = None
    session_start: list[str] = field(
        default_factory=lambda: ["identity", "handoff", "units", "decisions", "answers"])
    max_asks: int = 2
    cooldown_s: int = 600
    giveup_cooldown_s: int = 1800
    clear_timeout_s: int = 900
    busy_probe: dict[str, Any] | None = None    # {exec, timeout_s}
    provenance: Provenance = field(default_factory=Provenance)


@dataclass(slots=True)
class TickCheck(JsonMixin):
    id: str
    exec: str
    every_minutes: int = 10
    applies_to: Any = "orchestrator"   # role kind, role name, or a list of them
    enabled: bool = True
    provenance: Provenance = field(default_factory=Provenance)


@dataclass(slots=True)
class TickPolicy(JsonMixin):
    min_gap_minutes: int = 20
    checks: list[TickCheck] = field(default_factory=list)


@dataclass(slots=True)
class StatusHook(JsonMixin):
    exec: str | None = None
    ttl_s: int = 120
    timeout_s: int = 60
    provenance: Provenance = field(default_factory=Provenance)


@dataclass(slots=True)
class MoveHooks(JsonMixin):
    blockers: list[dict[str, Any]] = field(default_factory=list)   # {label, pidfile|argv|command, status, remedy}
    preflight: dict[str, Any] | None = None                         # {exec, timeout_s}
    carry: list[str] = field(default_factory=list)
    skip: list[str] = field(default_factory=list)
    max_carry_mb: int | None = None
    rehydrate: dict[str, Any] = field(
        default_factory=lambda: {"mode": "extend", "jobs": [], "exec": None, "timeout_s": 900})
    resume_note: str | None = None
    provenance: Provenance = field(default_factory=Provenance)


@dataclass(slots=True)
class SkillDef(JsonMixin):
    name: str
    dir: str
    for_: list[str] = field(default_factory=list)
    provenance: Provenance = field(default_factory=Provenance)


@dataclass(slots=True)
class SettingDef(JsonMixin):
    key: str
    type: str = "string"
    default: Any = None
    description: str = ""
    enum: list[Any] | None = None
    minimum: float | None = None
    maximum: float | None = None


@dataclass(slots=True)
class Framework(JsonMixin):
    """A resolved framework. `Framework.none()` is core-only (no roles, no tiers)."""
    name: str
    version: str = "1.0.0"
    api: int = API
    summary: str = ""
    requires_core: str = ">=1.0,<2"
    source: str = "builtin"                # builtin | user | path
    path: str | None = None
    digest: str | None = None
    extends: list[str] = field(default_factory=list)        # ancestor identities, root first
    requires: dict[str, Any] = field(default_factory=dict)  # {commands{}, runtimes[]}
    settings: dict[str, SettingDef] = field(default_factory=dict)
    setting_values: dict[str, Any] = field(default_factory=dict)
    roles: dict[str, RoleDef] = field(default_factory=dict)
    brief: list[BriefSection] = field(default_factory=list)
    tiers: TierTable = field(default_factory=TierTable)
    refresh: RefreshPolicy = field(default_factory=RefreshPolicy)
    ticks: TickPolicy = field(default_factory=TickPolicy)
    status: StatusHook = field(default_factory=StatusHook)
    move: MoveHooks = field(default_factory=MoveHooks)
    skills: dict[str, SkillDef] = field(default_factory=dict)
    ejected_from: str | None = None
    warnings: list[dict[str, Any]] = field(default_factory=list)  # framework_missing/invalid/incompatible
    broken: str | None = None              # the warning code when this is a stand-in for a broken framework

    @property
    def identity(self) -> str:
        return f"{self.name}@{self.version}" + (f"+{self.digest}" if self.digest else "")

    @property
    def is_none(self) -> bool:
        return self.name == "none" or self.broken is not None

    @classmethod
    def none(cls, *, broken: str | None = None, warning: dict | None = None) -> "Framework":
        """The core-only framework; `broken` marks it as standing in for a broken configured one."""
        fw = cls(name="none", summary="Core only: sessions, lanes via `lane run`, inbox, refresh, "
                                      "tick, moves. No roles.")
        fw.broken = broken
        if warning:
            fw.warnings.append(dict(warning))
        return fw
