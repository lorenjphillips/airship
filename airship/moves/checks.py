"""Pure preflight checks over facts, with stable ids and actionable remedies."""
from __future__ import annotations

from dataclasses import replace
import shlex

from .. import util
from ..model import Check, PERMISSION_LABELS, verdict

_GROUPS = {
    "unit": "exists alive not_moving on_move runtime_movable adopted self",
    "session": "id strategy sidecars exclusive dest_cli model ctx_limit trust mcp provider",
    "shared": "idle hard_wait blockers stack strays containers children",
    "git": "op_in_progress conflicts index_lock submodule_dirty lfs stash",
    "ws": "mode source_kept carry_size ignored left_behind nested_repo case_collision history repo_config",
    "dest": "reachable version same_host accepts capacity memory disk name path branch repo permissions tools toolchain ports case_insensitive",
}
_LEAVABLE = {"git.submodule_dirty", "ws.nested_repo"}
_REMEDIES = {
    "unit.exists": "choose a unit listed by airship status",
    "unit.alive": "finished; nothing to move",
    "unit.not_moving": "wait for or resume the existing move",
    "unit.on_move": "use a role that allows moves",
    "unit.runtime_movable": "use a runtime that supports idle resume",
    "session.id": "send it a first prompt, then retry",
    "session.sidecars": "replace session sidecar symlinks with regular files, then retry; --strict refuses omissions",
    "session.exclusive": "stop the other process driving this session",
    "session.dest_cli": "install and log in to the runtime on the destination",
    "session.ctx_limit": "choose a context limit inside the destination model window",
    "shared.hard_wait": "wait for the operation to finish",
    "shared.blockers": "finish the blocker, or add --after-blockers",
    "shared.stack": "stop the shared stack, or add --after-blockers",
    "git.op_in_progress": "finish or abort the git operation",
    "git.conflicts": "resolve the unmerged paths",
    "git.index_lock": "wait for the live git operation",
    "git.submodule_dirty": "commit and push submodule work, or add --leave git.submodule_dirty",
    "git.lfs": "install git-lfs on the destination and push local LFS objects",
    "ws.carry_size": "add large files to skip in .airship/move.json, or raise moves.max_carry_mb",
    "ws.nested_repo": "move the nested repo separately, or add --leave ws.nested_repo",
    "ws.case_collision": "rename the colliding paths",
    "ws.history": "give the destination access to the remote, or push the branch",
    "ws.repo_config": "airship repo trust <path>",
    "dest.reachable": "check the host connection and retry",
    "dest.version": "airship host deploy <host>",
    "dest.same_host": "choose another host",
    "dest.accepts": "choose a host that accepts this role",
    "dest.capacity": "wait for a slot, or add --to auto",
    "dest.memory": "free memory, or choose another host",
    "dest.disk": "free disk space, or choose another host",
    "dest.name": "add --rename NEW",
    "dest.path": "choose a new name with --rename NEW",
    "dest.repo": "give the destination access to the repo remote",
    "dest.permissions": "change the destination permission mode, or choose another host",
    "dest.tools": "install the missing tools on the destination",
    "dest.ports": "stop the listener before restarting the service",
}
CHECKS: dict[str, dict] = {f"{area}.{name}": {"area": area, "title": name.replace("_", " "),
                                          "remedy": _REMEDIES.get(f"{area}.{name}"),
                                          "leavable": f"{area}.{name}" in _LEAVABLE}
                          for area, names in _GROUPS.items() for name in names.split()}


def _check(id: str, level: str = "pass", detail: str = "", **extra) -> Check:
    data = CHECKS.get(id, {"area": "framework", "title": id, "leavable": True})
    return Check(id=id, level=level, title=extra.pop("title", data.get("title", id)),
                 area=data.get("area", id.split(".")[0]), detail=detail,
                 remedy=extra.pop("remedy", data.get("remedy") if level != "pass" else None),
                 leavable=extra.pop("leavable", data.get("leavable", False)), **extra)


def _details(value) -> str:
    if isinstance(value, list):
        return "; ".join(_details(v) for v in value)
    if isinstance(value, dict):
        return str(value.get("reason") or value.get("path") or value.get("args") or value)
    return str(value) if value is not None else ""


def run_source(facts: dict, opts: dict) -> list[Check]:
    opts = {**facts.get("options", {}), **{k: v for k, v in opts.items() if v is not None}}
    u, s, shared, g, ws = (facts.get(k) or {} for k in ("unit", "session", "shared", "git", "ws"))
    rows = []
    def add(id, level="pass", detail="", **kw):
        rows.append(_check(id, level, _details(detail), **kw))
    add("unit.exists", "pass" if u.get("exists", bool(u)) else "fail")
    add("unit.alive", "pass" if u.get("alive", False) else "info", "" if u.get("alive") else "finished; nothing to move")
    add("unit.not_moving", "fail" if u.get("moving") or u.get("move") else "pass", u.get("moving") or u.get("move"))
    add("unit.on_move", "fail" if u.get("on_move") == "refuse" else "pass")
    add("unit.runtime_movable", "fail" if s.get("runtime_movable") is False else "pass")
    unsafe = u.get("adopted") and u.get("move_safe") is False
    add("unit.adopted", "fail" if unsafe else "info" if u.get("adopted") else "pass",
        f"{u.get('name', 'unit')}: cannot safely stop and resume this adopted session; source unit is untouched and still running"
        if unsafe else "adopt in place" if u.get("adopted") else "",
        remedy=u.get("move_remedy") if unsafe else None)
    add("unit.self", "info" if u.get("self") else "pass", "forces --detach" if u.get("self") else "")
    strategy = opts.get("carry") if opts.get("carry") in ("resume", "handoff") else s.get("strategy", "resume")
    add("session.id", "fail" if u.get("kind", "session") == "session" and strategy != "fresh" and not s.get("id") else "pass")
    level = "warn" if strategy == "handoff" else "info"
    if s.get("strategy") == "handoff" and opts.get("carry") == "resume":
        level = "fail"
    add("session.strategy", level, s.get("strategy_reason") or strategy)
    add("session.sidecars", "warn" if s.get("warnings") else "pass",
        "session sidecar symlinks will not be carried: " + ", ".join(s["warnings"]) if s.get("warnings") else "")
    add("session.exclusive", "fail" if s.get("exclusive") else "pass", s.get("exclusive"))
    add("shared.idle", "pass" if shared.get("idle", True) else ("info" if opts.get("when") == "now" else "wait"),
        "current turn will be interrupted" if not shared.get("idle", True) and opts.get("when") == "now" else "")
    add("shared.hard_wait", "wait" if shared.get("hard_wait") else "pass", shared.get("hard_wait"))
    active = shared.get("blockers", [])
    if active:
        blocked_level = "wait" if opts.get("after_blockers") else "fail"
        add("shared.blockers", blocked_level, active, remedy=next((b.get("remedy") for b in active if b.get("remedy")), CHECKS["shared.blockers"]["remedy"]))
    else:
        add("shared.blockers")
    add("shared.stack", ("wait" if opts.get("after_blockers") else "fail") if shared.get("stack") else "pass", shared.get("stack"))
    for key in ("strays", "containers", "children"):
        add("shared." + key, "warn" if shared.get(key) else "pass", shared.get(key))
    for key in ("op_in_progress", "conflicts", "submodule_dirty"):
        add("git." + key, "fail" if g.get(key) else "pass", g.get(key))
    add("git.index_lock", "wait" if g.get("index_lock") else "pass")
    add("git.lfs", "fail" if g.get("lfs_missing") else "warn" if g.get("lfs_local") else "pass", g.get("lfs_local"))
    add("git.stash", "info" if g.get("stash") else "pass", f"{g.get('stash', 0)} stash entries stay on the source")
    mode = ws.get("mode", "none")
    add("ws.mode", "fail" if ws.get("invalid") else "info", ws.get("invalid") or mode,
        remedy=(ws.get("remedy") or "create the first repo commit before moving") if ws.get("invalid") else None)
    add("ws.source_kept", "warn" if mode == "git-sole" else "info" if mode == "git-shared" else "pass",
        "source checkout keeps its edits; do not edit both" if mode == "git-sole" else "")
    mb = ws.get("carry_mb", 0)
    add("ws.carry_size", "fail" if mb > opts.get("max_carry_mb", 500) else "warn" if mb > opts.get("warn_carry_mb", 100) else "pass", f"{mb:.1f} MB")
    for key in ("ignored", "left_behind"):
        add("ws." + key, ("info" if key == "ignored" else "warn") if ws.get(key) else "pass", ws.get(key))
    add("ws.nested_repo", "fail" if ws.get("nested_repo") else "pass", ws.get("nested_repo"))
    add("ws.case_collision", "fail" if ws.get("case_collisions") and opts.get("case_insensitive") else "pass", ws.get("case_collisions") if opts.get("case_insensitive") else "")
    history = ws.get("history_mb", 0)
    add("ws.history", "fail" if history > opts.get("max_history_mb", 2000) else "warn" if ws.get("history") == "full" and history > 100 else "info", f"{ws.get('history', 'thin')} history {history:.1f} MB")
    add("ws.repo_config", "warn" if ws.get("repo_config") else "pass", ws.get("repo_config"))
    rows += _framework(facts)
    return apply_leave(rows, opts.get("leave", []), opts.get("strict", False))


def _framework(facts):
    if facts.get("framework_error"):
        return [_check("framework.preflight", "fail", _details(facts["framework_error"]), leavable=True,
                       remedy="fix the framework preflight hook, or add --leave framework.preflight")]
    result = []
    for row in facts.get("framework_checks", []):
        c = row if isinstance(row, Check) else Check.from_json(row)
        if not c.id.startswith("framework."):
            c = replace(c, id="framework." + c.id)
        result.append(replace(c, area="framework", leavable=True))
    return result


def run_dest(facts: dict, opts: dict) -> list[Check]:
    d, s, spec = (facts.get(k) or {} for k in ("dest", "session", "spec"))
    rows = []
    def add(id, level="pass", detail="", **kw):
        rows.append(_check(id, level, _details(detail), **kw))
    add("dest.reachable", "pass" if d.get("reachable", True) else "fail")
    sv = util.version_tuple(d.get("source_version"))
    dv = util.version_tuple(d.get("version"))
    add("dest.version", "fail" if sv and dv and sv[0] != dv[0] else "warn" if sv and dv and sv != dv else "pass",
        f"source {d.get('source_version', '')}; destination {d.get('version', '')}")
    add("dest.same_host", "fail" if d.get("same_host") else "pass")
    add("dest.accepts", "fail" if spec.get("role") and spec["role"] not in d.get("accepts", [spec["role"]]) else "pass")
    add("dest.capacity", "fail" if d.get("capacity_reason") else "pass", d.get("capacity_reason"))
    memory = d.get("memory")
    minimum = d.get("capacity", {}).get("min_free_pct", 10)
    add("dest.memory", "fail" if memory is not None and memory < minimum else "pass", f"{memory}% free" if memory is not None else "")
    disk = d.get("disk")
    add("dest.disk", "fail" if disk is not None and disk < d.get("disk_required", 5) else "pass",
        f"{disk} GB free; need {d.get('disk_required', 5)} GB" if disk is not None else "")
    add("dest.name", "fail" if d.get("name_taken") else "pass")
    add("dest.path", "fail" if d.get("path_taken") else "pass", d.get("lands_at"))
    add("dest.branch", "warn" if d.get("branch_rename") else "pass", d.get("branch_rename"))
    add("dest.repo", "warn" if d.get("repo_reachable") is False else "info", d.get("repo") or "new mirror from the full bundle")
    source, dest = d.get("source_permissions", "ask"), d.get("permissions", "ask")
    modes = {"ask": 0, "auto": 1, "unattended": 2}
    required = d.get("requires_unattended")
    level = "pass" if source == dest else "warn" if modes[dest] < modes[source] else "info"
    if dest != "unattended" and required in ("required", "recommended"):
        level = "fail" if required == "required" else "warn"
    command = ["airship", "host", "set", facts.get("host", "<host>"), "--permissions", "unattended", "--confirm", "unattended " + facts.get("host", "<host>")]
    add("dest.permissions", level, f"{PERMISSION_LABELS[source]} → {PERMISSION_LABELS[dest]}; destination policy applies", command=command if level in ("warn", "fail") else None,
        operator_only=level in ("warn", "fail"))
    tools = d.get("tools", {})
    missing = [name for name, path in tools.items() if not path]
    add("dest.tools", "fail" if set(missing) & set(d.get("required_tools", [])) else "warn" if missing else "pass", missing)
    for key in ("toolchain", "ports"):
        add("dest." + key, "warn" if d.get(key) else "pass", d.get(key))
    add("dest.case_insensitive", "info" if d.get("case_insensitive") else "pass")
    add("ws.case_collision", "fail" if d.get("case_insensitive") and d.get("case_collisions") else "pass", d.get("case_collisions") if d.get("case_insensitive") else "")
    if d.get("lfs_missing"):
        add("git.lfs", "fail", "destination lacks git-lfs")
    cli = s.get("dest_cli") or {}
    below = cli.get("version") and util.version_tuple(cli["version"]) < util.version_tuple(cli.get("min_version"))
    bad = cli and (not cli.get("installed") or cli.get("logged_in") is False or below and s.get("strategy") != "handoff")
    older = cli.get("version") and s.get("source_version") and util.version_tuple(cli["version"]) < util.version_tuple(s["source_version"])
    add("session.dest_cli", "fail" if bad else "warn" if older else "pass", cli.get("version", ""), remedy=cli.get("remedy") or CHECKS["session.dest_cli"]["remedy"])
    add("session.strategy", "fail" if s.get("strategy") == "handoff" and opts.get("carry") == "resume" else "warn" if s.get("strategy") == "handoff" else "info", s.get("strategy_reason", s.get("strategy", "resume")))
    provider = s.get("provider", {})
    add("session.provider", "fail" if provider.get("ready") is False else "pass",
        provider.get("code", ""), remedy=provider.get("hint"))
    add("session.model", "fail" if s.get("model", {}).get("invalid") else "warn" if s.get("model", {}).get("missing") or s.get("model", {}).get("changed") else "info", s.get("resolution_error") or s.get("model", {}))
    add("session.ctx_limit", "fail" if s.get("ctx_limit", {}).get("invalid") else "pass", s.get("ctx_limit", {}))
    add("session.trust", "info", "airship-created workspace trust is recorded on the destination")
    add("session.mcp", "warn" if s.get("mcp") else "pass", s.get("mcp"))
    rows += _framework(facts)
    return apply_leave(rows, opts.get("leave", []), opts.get("strict", False))


def apply_leave(checks: list[Check], leave: list[str], strict: bool = False) -> list[Check]:
    result = []
    leave = set(leave.split(",") if isinstance(leave, str) else leave or [])
    for c in checks:
        if c.id in leave and c.leavable and c.level == "fail":
            c = replace(c, level="warn", detail=(c.detail + "; left behind by request").lstrip("; "))
        if strict and c.level == "warn":
            c = replace(c, level="fail")
        result.append(c)
    return result


def render(report: dict) -> str:
    rows = [c if isinstance(c, Check) else Check.from_json(c) for c in report.get("checks", [])]
    text = [f"Move {report.get('unit', '')}  {report.get('from', '')} → {report.get('to', '')} ({'now' if report.get('when') == 'now' else 'at next idle'})"]
    order = {"fail": 0, "wait": 1, "warn": 2, "info": 3, "pass": 4}
    for c in sorted(rows, key=lambda c: order.get(c.level, 4)):
        if c.level == "pass":
            continue
        line = f"  {c.level.upper():4} {c.id:24} {c.title}"
        if c.detail:
            line += " — " + c.detail
        text.append(line)
        if c.remedy:
            text.append("       fix" + (" (operator)" if c.operator_only else "") + ": " + (shlex.join(c.command) if c.command else c.remedy))
    text.append(f"  PASS {sum(c.level == 'pass' for c in rows)} checks")
    plan = report.get("plan", {})
    ws = plan.get("workspace", {})
    if ws.get("carry"):
        text.append("  Carry " + ", ".join(f"{v} {k}" for k, v in ws["carry"].items() if not isinstance(v, (list, dict))))
    if ws.get("lands_at"):
        text.append("  Lands " + ws["lands_at"])
    if plan.get("deps"):
        text.append("  Rebuilds " + ", ".join(map(str, plan["deps"])))
    if verdict(rows) == "fail":
        text.append(f"Not moved: {sum(c.level == 'fail' for c in rows)} checks failed")
    return "\n".join(text)
