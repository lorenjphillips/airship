"""Freeze safety based on process ancestry, workspace ownership and declared blockers."""
from __future__ import annotations

import json
import os
from pathlib import Path
import re

from .. import errors, runtimes, util
from ..host import platform, procs
from ..repo import checkout

IRREVERSIBLE: tuple[str, ...] = (
    r"(?:^|[/\s])git\s+(?:\S+\s+)*(?:push|commit|rebase|merge|am)\b",
    r"\b\w+\s+(?:pr|mr)\s+(?:merge|create)\b",
    r"\b(?:npm|pnpm|yarn|bun|cargo)\s+publish\b",
    r"\btwine\s+upload\b", r"\bdocker\s+push\b",
    r"\bterraform\s+(?:apply|destroy)\b", r"\bpulumi\s+up\b",
    r"\bkubectl\s+(?:apply|delete|rollout)\b", r"\bhelm\s+(?:install|upgrade)\b",
)


def _pane_unit(spec, unit, row):
    # Saved specs may contain an old/null PID. Only this live pane owns the stop.
    current = {**spec, **unit.to_json(), "pane_pid": row.pane_pid}
    current.pop("pid", None)
    current.pop("agent_pid", None)
    return current


def _tree(unit: dict, table: list[dict]) -> list[dict]:
    root = int(unit.get("agent_pid") or unit.get("pid") or unit.get("pane_pid") or 0)
    if unit.get("in_place") and not unit.get("agent_pid"):
        candidates = procs.proc_tree(root, table)
        adapter = runtimes.get(unit["runtime"]) if unit.get("runtime") else None
        found = next((p for p in candidates if adapter and adapter.detect(p.get("args", ""))), None)
        if not found:
            return []
        root = found["pid"]
    return procs.proc_tree(root, table)


def _excluded(table: list[dict]) -> set[int]:
    return {os.getpid(), *procs.ancestors(os.getpid(), table)} | {
        p["pid"] for p in table if p.get("pgid") == os.getpgrp()}


def classify(procs: list[dict], unit: dict) -> dict:
    tree = _tree(unit, procs)
    excluded = _excluded(procs)
    tree = [p for p in tree if p["pid"] not in excluded]
    root = tree[0]["pid"] if tree else 0
    # The agent's own argv carries its prompt; prose such as "git status" there is not an operation.
    adapter = runtimes.get(unit["runtime"]) if unit.get("runtime") else None
    ops = [p for p in tree if not (adapter and adapter.detect(p.get("args", "")))]
    irreversible = [p for p in ops if any(re.search(pattern, p.get("args", " ".join(p.get("argv", [])))) for pattern in IRREVERSIBLE)]
    hard = [p.get("args", "git operation") for p in ops if re.search(r"(?:^|[/\s])git\s", p.get("args", ""))]
    hard += [p.get("args", "irreversible operation") for p in irreversible]
    for key in ("dialog", "refresh_phase", "busy_probe", "index_lock"):
        if unit.get(key):
            hard.append(str(unit[key]))
    stray = strays(unit, procs)
    return {"agent": [root] if any(p["pid"] == root for p in tree) else [],
            "children": [p["pid"] for p in tree if p["pid"] != root],
            "strays": stray if unit.get("owns_worktree") else [],
            "unowned_strays": [] if unit.get("owns_worktree") else stray,
            "irreversible": irreversible,
            "hard_wait": list(dict.fromkeys(hard))}


def blockers(unit: dict, decls: list[dict]) -> list[dict]:
    table = unit.get("procs") if "procs" in unit else procs.proc_table()
    tree = _tree(unit, table)
    pids = {p["pid"] for p in tree}
    cwd = unit.get("cwd") or unit.get("dir") or os.getcwd()
    expanded = []
    for d in decls:
        if not isinstance(d, dict):
            raise errors.refused("move blockers must be objects", "preflight_failed")
        if "process_argv" in d or "lock_files" in d:
            expanded += [{"label": p, "argv": p, "status": "wait"} for p in d.get("process_argv", [])]
            expanded += [{"label": p, "pidfile": p, "status": "wait"} for p in d.get("lock_files", [])]
        else:
            expanded.append(d)
    active = []
    for d in expanded:
        reason = ""
        if d.get("pidfile"):
            try:
                pid = int((Path(cwd) / d["pidfile"]).read_text().strip())
                if pid in pids:
                    reason = f"pid {pid} is running"
            except (OSError, ValueError):
                pass
        elif d.get("argv"):
            try:
                pattern = re.compile(d["argv"])
                matches = [p for p in tree if pattern.search(p.get("args", ""))]
                if matches:
                    reason = matches[0].get("args") or "matching process"
            except (re.error, TypeError):
                raise errors.refused("invalid move blocker regex", "preflight_failed", hint="fix the blocker pattern before moving")
        elif d.get("command"):
            if not checkout.trusted(cwd):
                continue
            p = util.run(platform.shell_command(d["command"]), cwd=cwd, timeout=10)
            if not p.ok:
                reason = (p.out.splitlines() or [p.err or f"exit {p.rc}"])[0]
        elif d.get("compose_project"):
            try:
                pattern = re.compile(d["compose_project"])
            except (re.error, TypeError) as exc:
                raise errors.refused("invalid move blocker regex", "preflight_failed", hint="fix the blocker pattern before moving") from exc
            if any(pattern.search(c.get("project", "")) for c in containers(unit)):
                reason = "compose project is running"
        if reason:
            active.append({**d, "status": d.get("status", "wait"), "reason": util.one_line(reason, 240)})
    return active


def strays(unit: dict, procs: list[dict]) -> list[int]:
    raw = unit.get("workspace_root") or unit.get("cwd") or unit.get("dir")
    if not raw:
        return []
    root = os.path.realpath(raw)
    if root == os.path.sep:
        return []
    excluded = _excluded(procs) | {p["pid"] for p in _tree(unit, procs)}
    if unit.get("in_place"):
        excluded.add(unit.get("pane_pid"))
    candidates = [p["pid"] for p in procs if p["pid"] not in excluded and p.get("uid") == os.getuid()]
    cwds = {p["pid"]: p["cwd"] for p in procs if p.get("cwd")}
    missing = [p for p in candidates if p not in cwds]
    cwds.update(globals()["procs"].proc_cwds(missing))
    return sorted(p for p in candidates if p in cwds and
                  os.path.commonpath([os.path.realpath(cwds[p]), root]) == root)


def _docker_rows() -> list[dict]:
    p = util.run(["docker", "ps", "-q"], timeout=5)
    ids = p.out.split() if p.ok else []
    if not ids:
        return []
    result = util.run(["docker", "inspect", *ids], timeout=5)
    try:
        return json.loads(result.out) if result.ok else []
    except ValueError:
        return []


def containers(unit: dict) -> list[dict]:
    raw = unit.get("workspace_root") or unit.get("cwd") or unit.get("dir")
    if not raw:
        return []
    root = os.path.realpath(raw)
    if root == os.path.sep:
        return []
    owned = []
    label_prefix = ".".join(("com", "docker", "compose", "project"))
    for row in _docker_rows():
        labels = (row.get("Config") or {}).get("Labels") or {}
        working = labels.get(label_prefix + ".working_dir", "")
        mounts = [m.get("Source", "") for m in row.get("Mounts", []) if m.get("Type") == "bind"]
        paths = [working] + mounts
        if any(p and os.path.commonpath([os.path.realpath(p), root]) == root for p in paths):
            owned.append({"id": row.get("Id"), "name": row.get("Name", "").lstrip("/"),
                          "project": labels.get(label_prefix, ""),
                          "working_dir": working, "mounts": mounts})
    return owned


def _shared_stack(unit: dict, table: list[dict]) -> list[dict]:
    args = [p.get("args", "") for p in _tree(unit, table)]
    running = [a for a in args if re.search(r"\bdocker(?:\s+compose|\-compose)\b.*\bup\b", a)]
    if not running:
        return []
    root = os.path.realpath(unit.get("workspace_root") or unit.get("cwd") or unit.get("dir") or os.curdir)
    wanted = []
    for arg in running:
        project = re.search(r"(?:-p|--project-name)(?:=|\s+)([^\s]+)", arg)
        wanted.append(project[1] if project else os.path.basename(root))
    prefix = ".".join(("com", "docker", "compose", "project"))
    shared = []
    for row in _docker_rows():
        labels = (row.get("Config") or {}).get("Labels") or {}
        working = labels.get(prefix + ".working_dir")
        if working and labels.get(prefix) in wanted and os.path.commonpath([os.path.realpath(working), root]) != root:
            shared.append({"project": labels[prefix], "working_dir": working, "reason": "shared compose stack is outside the workspace"})
    return shared


def ports(pids: list[int]) -> list[int]:
    return sorted({port for values in procs.listening_ports(pids).values() for port in values})


def kill_and_confirm(pids: list[int], grace: float = 5.0) -> list[int]:
    table = procs.proc_table()
    excluded = _excluded(table)
    permitted = {p["pid"] for p in table if p.get("uid") == os.getuid()}
    targets = set(pids) - excluded
    targets &= permitted
    parents = {p["pid"]: p["ppid"] for p in table}
    def depth(pid):
        count, seen = 0, set()
        while pid in parents and pid not in seen:
            seen.add(pid)
            pid = parents[pid]
            count += 1
        return count
    # The host helper takes root-first order and signals it in reverse.
    order = sorted(targets, key=lambda p: (depth(p), p))
    procs.kill_pids(order, grace=grace)
    # Include excluded live requested pids, so a caller cannot mistake a refusal for death.
    return sorted(p for p in set(pids) if procs.pid_alive(p))
