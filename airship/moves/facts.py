"""Read-only move facts; runtime details come exclusively from adapters."""
from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import shlex
import socket

from .. import VERSION, errors, inventory, paths, runtimes, store, util
from ..core import decisions, models, placement, state, units
from ..core.activity import Poll, unit_activity, _runtime
from ..host import platform, procs
from ..model import Unit, UNIT_NAME_RE, ROLE_PRESETS
from ..repo import checkout
from ..repo.git import _git_dir, _has_commit, _try, git, z
from ..repo.identity import identity
from ..runtimes.base import SessionRef
from ..framework import exec as fw_exec
from ..framework.model import Framework
from . import carry, deps, freeze, workspace



def _tools(names: list[str], fresh: bool = False) -> dict:
    path = paths.state_dir() / "tools.json"
    cache = store.read_json(path, {}).get("move", {})
    if not fresh and util.now() - cache.get("at", 0) < 600 and set(names) <= set(cache.get("commands", {})):
        return cache["commands"]
    result = {}
    for name in sorted(set(names)):
        p = util.run(platform.shell_command("command -v " + shlex.quote(name)), timeout=10)
        result[name] = p.out.strip() if p.ok else None
    store.update_json(path, lambda doc: {**doc, "move": {"at": util.now(), "commands": result}})
    return result


def source_facts(ctx, unit: str, opts: dict) -> dict:
    poll = getattr(ctx, "_airship_poll", None) or Poll.take()
    if ":%" in unit:
        target = unit
        row = next((r for r in poll.rows() if f"{r.server}:{r.pane_id}" == target), None)
        if row is None:
            return {"unit": {"exists": False, "name": target}, "host": ctx.host_id, "version": VERSION}
        runtime, process = _runtime(poll.view(row))
        unit = opts.get("rename") or (row.session if UNIT_NAME_RE.fullmatch(row.session) else "pane-" + row.pane_id[1:])
        u = Unit(name=unit, host=ctx.host_id, runtime=runtime, origin="adopted", in_place=True,
                 role="agent", caps=ROLE_PRESETS["agent"], pane_id=row.pane_id, pane_pid=row.pane_pid,
                 server=row.server, socket=row.socket, target=row.target, dir=row.cwd)
        argv = process.get("argv") or shlex.split(process.get("args", "")) if process else []
        observed = runtimes.get(runtime).parse_observed(argv) if runtime and process else {}
        u.session_id, u.permission = observed.get("session_id"), observed.get("permission", "ask")
        st = {**u.to_json(), "adopt_from": target, "session_id": u.session_id, "on_move": "resume"}
        spec = {}
    else:
        st = state.get(unit)
        if not st:
            return {"unit": {"exists": False, "name": unit}, "host": ctx.host_id, "version": VERSION}
        u = units.find(unit)
        spec = store.read_json(paths.unit_dir(unit) / "spec.json", {})
    spec = {**u.to_json(), **spec, **st, "name": unit}
    spec["cwd"] = spec.get("cwd") or spec.get("dir") or str(Path.home())
    row = next((r for r in poll.rows() if r.pane_id == u.pane_id and r.socket == u.socket), None)
    if row:
        spec = freeze._pane_unit(spec, u, row)
    pv = poll.view(row) if row else None
    activity, observation = unit_activity(u, pv, st, [])
    classes = freeze.classify(poll.procs, spec)
    spec["other_cwds"] = [r.cwd for r in poll.rows() if r.pane_id != u.pane_id and not r.pane_dead]
    other = classes["strays"] + classes["unowned_strays"]
    if other:
        spec["other_cwds"] += list(procs.proc_cwds(other).values())
    mode = workspace.classify(spec["cwd"], spec)
    root = workspace._toplevel(spec["cwd"]) or os.path.realpath(spec["cwd"])
    effective = workspace._settings(ctx, root, opts)
    gitfacts, wsfacts = {}, {"mode": mode, "root": root, "left_behind": [], "carry_mb": 0,
                            "case_collisions": [], "nested_repo": [], "repo_config": []}
    if mode != "none" and workspace._inside(str(paths.home()), root):
        return {"host": ctx.host_id, "version": VERSION, "spec": spec, "unit": {**spec, "exists": True, "alive": bool(row and not row.pane_dead)},
                "ws": {"mode": mode, "invalid": "AIRSHIP_HOME is inside the workspace", "remedy": "put AIRSHIP_HOME outside the workspace before moving"}}
    if mode.startswith("git"):
        ident = identity(root)
        if workspace._inside(root, str(Path.home())):
            ident["home_rel"] = os.path.relpath(root, Path.home())
        spec["repo"] = ident
        head = _try(root, "rev-parse", "--verify", "HEAD")
        if not head:
            return {"host": ctx.host_id, "version": VERSION, "spec": spec, "unit": {**spec, "exists": True, "alive": bool(row and not row.pane_dead)},
                    "ws": {"mode": mode, "invalid": "git workspace has no commit; create its first commit before moving"}}
        names = z(root, "diff", "--name-only", "--no-renames", "-z", "HEAD")
        untracked = z(root, "ls-files", "--others", "--exclude-standard", "-z")
        ignored = carry.select_ignored(root, carry=effective.get("carry", []), skip=effective.get("skip", []), max_mb=effective.get("max_file_mb", 10)) if effective.get("carry_ignored", True) else {"carry": [], "not_carried": []}
        nested = [p for p in untracked if (Path(root) / p / ".git").exists()]
        allpaths = sorted(set(names + untracked + ignored["carry"]))
        size = sum(os.lstat(Path(root) / p).st_size for p in allpaths if os.path.isfile(Path(root) / p) or os.path.islink(Path(root) / p)) / 1e6
        wsfacts.update(identity=ident, head=_try(root, "rev-parse", "HEAD"),
                       branch=_try(root, "symbolic-ref", "--short", "HEAD"),
                       ignored=ignored["carry"], not_carried=ignored["not_carried"],
                       left_behind=[p for p in ignored["not_carried"] if p["why"] == "over per-file cap"],
                       carry_mb=size, case_collisions=carry.case_collisions(z(root, "ls-files", "-z") + allpaths), nested_repo=nested,
                       deps=deps.plan(root, effective.get("framework_jobs", []), effective.get("rehydrate_mode", "extend")))
        wsfacts["carry"] = {"staged": len(z(root, "diff", "--cached", "--name-only", "-z", "HEAD")),
                            "unstaged": len(z(root, "diff", "--name-only", "-z")),
                            "untracked": len(untracked), "ignored": len(ignored["carry"]), "mb": size,
                            "ignored_examples": ignored["carry"][:5]}
        have = [h for h in (opts.get("have") or [])[:200] if _has_commit(root, h)]
        history = git(root, "rev-list", "--objects", "--disk-usage", "HEAD", *(["--not", *have] if have else []))
        wsfacts["history_mb"] = int(history.out.strip()) / 1e6 if history.ok and history.out.strip().isdigit() else 0
        wsfacts["history"] = "thin" if have else "full"
        wsfacts["pins"] = {name: (Path(root) / name).read_text().strip() for name in
                           (".nvmrc", ".node-version", ".python-version") if (Path(root) / name).is_file()}
        sizes = [str(Path(root) / j.get("dir", ".") / dep) for j in wsfacts["deps"]
                 for dep in ("node_modules", ".venv", "vendor", "deps", ".dart_tool")
                 if (Path(root) / j.get("dir", ".") / dep).exists()]
        if sizes:
            du = util.run(["du", "-sk", *sorted(set(sizes))], timeout=3)
            wsfacts["deps_mb"] = sum(int(line.split()[0]) for line in du.out.splitlines() if line.split() and line.split()[0].isdigit()) / 1000
            wsfacts["deps_size_partial"] = not du.ok
        submodules = []
        for line in _try(root, "submodule", "status", "--recursive").splitlines():
            if line[:1] in ("+", "U"):
                submodules.append(line)
            elif line:
                parts = line.strip().split()
                if len(parts) > 1 and _try(str(Path(root) / parts[1]), "status", "--porcelain"):
                    submodules.append(parts[1])
        for entry in z(root, "diff", "--cached", "--raw", "-z", "HEAD"):
            if entry.startswith(":") and any(part.lstrip(":") == "160000" for part in entry.split()[:2]):
                submodules.append("staged submodule change")
        index_lock = (Path(_git_dir(root)) / "index.lock").exists()
        gitfacts.update(op_in_progress=workspace._operations(root),
                        conflicts=z(root, "diff", "--name-only", "--diff-filter=U", "-z"),
                        index_lock=index_lock, submodule_dirty=submodules,
                        stash=len(_try(root, "stash", "list").splitlines()),
                        lfs="filter=lfs" in _try(root, "show", "HEAD:.gitattributes"))
        if index_lock:
            classes["hard_wait"].append("git index is locked")
        upstream = _try(root, "rev-parse", "--abbrev-ref", "@{upstream}")
        base = _try(root, "merge-base", "HEAD", upstream) if upstream else "HEAD"
        text = _try(root, "show", f"{base or 'HEAD'}:.airship/move.json")
        try:
            repo_config = json.loads(text) if text else {}
        except ValueError:
            repo_config = {}
            wsfacts["repo_config"].append("invalid repo move configuration")
        declared = freeze.blockers({**spec, "procs": poll.procs}, effective.get("blockers", []))
        if text and not upstream:
            wsfacts["repo_config"].append("repo move configuration is read from HEAD without an upstream")
        if (_try(root, "show", f"{base or 'HEAD'}:.airship/rehydrate") or any("command" in b for b in repo_config.get("blockers", []))) and not checkout.trusted(root):
            wsfacts["repo_config"].append("repo executables are skipped until the repo is trusted")
    else:
        declared = freeze.blockers({**spec, "procs": poll.procs}, effective.get("blockers", []))
        if mode == "dir":
            names = []
            for top, dirs, files in os.walk(root, followlinks=False):
                dirs[:] = [d for d in dirs if not carry._skipped(root, os.path.relpath(Path(top) / d, root), effective.get("skip", []))]
                links = [d for d in dirs if (Path(top) / d).is_symlink()]
                names.extend(os.path.relpath(Path(top) / f, root) for f in files + dirs)
                dirs[:] = [d for d in dirs if d not in links]
            names = [p for p in names if not carry._skipped(root, p, effective.get("skip", []))]
            wsfacts.update(carry_mb=sum(os.lstat(Path(root) / p).st_size for p in names) / 1e6,
                           case_collisions=carry.case_collisions(names),
                           deps=deps.plan(root, effective.get("framework_jobs", []), effective.get("rehydrate_mode", "extend")))
    session = {"strategy": "fresh", "id": None, "bytes": 0, "exclusive": ""}
    if u.runtime and u.kind == "session":
        adapter = runtimes.get(u.runtime)
        ref = adapter.session_ref(u, pv)
        own = {p["pid"] for p in workspace.procs.proc_tree(u.pane_pid or 0, poll.procs)}
        foreign = sorted(set(ref.open_by) - own)
        session.update(ref.to_json(), exclusive="session also driven by " + str(foreign) if foreign else "",
                       strategy=adapter.carry_strategy(ref, {})[0],
                       last_step=adapter.last_step(ref.files[0] if ref.files else None),
                       runtime_movable=adapter.caps.idle_resume)
    elif u.kind != "session":
        session["strategy"] = "restart"
    shared = {**classes, "idle": activity.activity in ("idle", "done", "stopped"),
              "blockers": declared, "containers": freeze.containers(spec), "ports": freeze.ports([p["pid"] for p in _unit_tree(spec, poll.procs)]),
              "dialog": observation.blocked.to_json() if observation.blocked else None}
    shared["strays"] = other
    shared["stack"] = freeze._shared_stack(spec, poll.procs)
    if observation.blocked:
        shared["hard_wait"].append("dialog: " + observation.blocked.kind)
    if st.get("phase") in ("handoff", "clearing", "reinject", "refreshing"):
        shared["hard_wait"].append("refresh in progress")
    caller = getattr(ctx, "_values", {}).get("caller")
    spec["procs"] = _unit_tree(spec, poll.procs)
    spec["unit"] = unit
    if spec.get("provider"):
        from ..core import providers
        spec["provider_record"] = providers.get(ctx, spec["provider"])
    result = {"host": ctx.host_id, "version": VERSION, "spec": spec,
            "unit": {**spec, "exists": True, "alive": bool(row and not row.pane_dead),
                     "moving": st.get("move"), "adopted": u.origin == "adopted", "self": bool(caller and caller.unit == unit)},
            "session": session, "shared": shared, "git": gitfacts, "ws": wsfacts,
            "from_env": {"home": str(Path.home())}, "options": effective}
    if u.origin == "adopted":
        result["unit"].update(
            move_safe=bool(classes.get("agent") and session.get("id") and session.get("strategy") == "resume"
                           and session.get("runtime_movable")),
            move_remedy="reparent the adopted session with airship adopt <pane> --reparent, then retry the move")
    with store.locked(paths.decisions_dir() / ".lock"):
        result["decisions"] = [d.id for d in decisions._all() if d.asker.get("kind") == "unit" and
                               d.asker.get("unit") == unit and (d.status == "open" or d.status == "answered" and not d.delivered)]
    _framework_facts(ctx, result, "src", root, poll.procs)
    return result


def _framework_facts(ctx, facts: dict, side: str, cwd: str, table: list[dict]) -> None:
    fw = ctx.fw if ctx.has("fw") or "fw" in getattr(ctx, "_loaders", {}) else None
    if not fw:
        return
    payload = {"side": side, "unit": facts.get("unit") or facts.get("spec"), "spec": facts.get("spec"),
               "process_tree": table, "cwd": cwd, "repo": facts.get("ws", {}).get("identity"),
               "mode": facts.get("ws", {}).get("mode"), "$cwd": cwd, "$host": {"id": ctx.host_id}}
    hook = fw.move.preflight
    if hook and hook.get("exec"):
        try:
            result = fw_exec.call(fw, hook["exec"], "move.preflight", payload, timeout=hook.get("timeout_s", 60))
            facts["framework_checks"] = result.get("checks", [])
        except errors.AirshipError as e:
            facts["framework_error"] = e.details.get("stderr_tail") or e.message
    busy = fw.refresh.busy_probe
    if side == "src" and busy and busy.get("exec"):
        try:
            result = fw_exec.call(fw, busy["exec"], "refresh.busy", payload, timeout=busy.get("timeout_s", 10))
            if result.get("busy"):
                facts["shared"]["hard_wait"].append(result.get("reason") or "framework busy probe")
        except errors.AirshipError as e:
            facts["shared"]["hard_wait"].append("busy probe failed: " + e.message)


def _unit_tree(spec, table):
    return procs.proc_tree(int(spec.get("pid") or spec.get("pane_pid") or 0), table)


def dest_facts(ctx, spec: dict, opts: dict) -> dict:
    host = inventory.get(ctx.cfg, ctx.host_id)
    source = opts.get("source_facts") or {}
    ws = source.get("ws") or opts.get("workspace") or {}
    ident = spec.get("repo") or ws.get("identity") or {}
    repo = checkout.resolve(ctx, ident) if ident else None
    name = opts.get("rename") or spec.get("name")
    if not isinstance(name, str) or not UNIT_NAME_RE.fullmatch(name):
        raise errors.usage("invalid destination unit name", "invalid_name")
    mapping = {source.get("from_env", {}).get("home", str(Path.home())): str(Path.home())}
    mode = ws.get("mode", "git-sole" if ident else "none")
    if mode.startswith("git"):
        landing = paths.worktrees_dir() / util.safe_name(ident.get("name", "repo")) / name
    elif mode == "dir":
        landing = Path(workspace._dir_root(ws, name, mapping, []))
    else:
        mapped = workspace.map_path(spec.get("cwd") or ws.get("root") or str(Path.home()), mapping)
        landing = Path(mapped) if os.path.isdir(mapped) else Path.home()
    cap = placement.capacity(ctx, ctx.host_id)
    if opts.get("move_id"):
        held = [r for r in store.read_json(paths.state_dir() / "reservations.json", [])
                if r.get("move_id") == opts["move_id"] and r.get("expires", 0) > util.now()]
        cap.reserved = max(0, cap.reserved - len(held))
        cap.heavy_used = max(0, cap.heavy_used - sum(r.get("weight") == "heavy" for r in held))
    required_tools = list(opts.get("requires_commands", []))
    metadata = spec.get("worktree") or {}
    required_mode = opts.get("requires_unattended") or metadata.get("requires_unattended")
    for command, requirement in metadata.get("requires", {}).get("commands", {}).items():
        roles = requirement.get("for_roles", []) if isinstance(requirement, dict) else []
        if not roles or spec.get("framework_role") in roles or spec.get("role") in roles:
            required_tools.append(command)
    fw = ctx.fw if ctx.has("fw") or "fw" in getattr(ctx, "_loaders", {}) else None
    if fw:
        role = fw.roles.get(spec.get("framework_role"))
        if role:
            rank = {"required": 2, "recommended": 1}
            required_mode = max((required_mode, role.requires_unattended), key=lambda m: rank.get(m, 0))
        for command, requirement in fw.requires.get("commands", {}).items():
            roles = requirement.get("for_roles", []) if isinstance(requirement, dict) else []
            if not roles or spec.get("framework_role") in roles or spec.get("role") in roles:
                required_tools.append(command)
    tools = _tools([j["argv"][0] for j in ws.get("deps", []) if j.get("argv")] + required_tools, opts.get("fresh", False))
    owner = checkout._owned(str(landing))
    path_taken = mode != "none" and os.path.lexists(landing) and (not owner or owner.get("unit") != name or bool(_try(str(landing), "status", "--porcelain")))
    facts = {"host": ctx.host_id, "version": VERSION, "spec": spec, "have": have_tips(ctx, ident) if ident else [],
             "dest": {"reachable": True, "version": VERSION, "source_version": source.get("version", VERSION),
                      "same_host": (spec.get("host") or opts.get("from")) == ctx.host_id,
                      "accepts": host.accepts, "capacity": cap.to_json(),
                      "capacity_reason": placement.fits(cap, spec.get("role", "agent"), spec.get("weight")),
                      "memory": cap.mem_free_pct, "disk": platform.disk_free_gb(str(landing.parent)),
                      "disk_required": opts.get("disk_floor_gb", 5) + 3 * ws.get("carry_mb", 0) / 1000 + ws.get("deps_mb", opts.get("deps_mb", 0)) / 1000,
                      "name_taken": bool(state.get(name)), "path_taken": path_taken,
                      "lands_at": str(landing), "repo": repo, "repo_reachable": bool(repo) or bool(ident.get("url") and checkout.can_reach(ident["url"])),
                      "permissions": host.mode, "source_permissions": spec.get("permission", "ask"),
                      "requires_unattended": required_mode, "tools": tools,
                      "required_tools": required_tools,
                      "case_insensitive": platform.case_insensitive(str(landing.parent)),
                      "case_collisions": ws.get("case_collisions", []), "ports": []}}
    missing_tags = set(metadata.get("needs", {}).get("host_tags", [])) - set(cap.tags)
    if missing_tags:
        facts["dest"]["capacity_reason"] = "missing host tags: " + ", ".join(sorted(missing_tags))
    for port in source.get("shared", {}).get("ports", []):
        with socket.socket() as s:
            try:
                s.bind(("127.0.0.1", int(port)))
            except OSError:
                facts["dest"]["ports"].append(port)
    if spec.get("runtime"):
        adapter = runtimes.get(spec["runtime"])
        check = adapter.check(fresh=opts.get("fresh", False))
        session = {"dest_cli": check.to_json(), "source_version": source.get("session", {}).get("runtime_version"),
                   "mcp": [], "model": {}, "ctx_limit": {}}
        strategy, reason = adapter.carry_strategy(SessionRef.from_json({"id": None, **source.get("session", {})}),
                                                 {**facts, "version": check.version, "runtime_version": check.version})
        session.update(strategy=strategy, strategy_reason=reason)
        model_source = spec.get("model_source", "default")
        flags = {"provider": spec.get("provider"), **{k: opts[k] for k in ("model", "effort", "ctx_limit") if opts.get(k) is not None}}
        if spec.get("provider"):
            from ..core import providers
            try:
                record = providers.require(ctx, spec["runtime"], spec["provider"], spec.get("model"))
                original = spec.get("provider_record")
                if original and any(record.get(key) != original.get(key) for key in ("base_url", "wire_api", "headers")):
                    raise errors.refused("destination provider endpoint differs from the source", "provider_unavailable",
                                         hint="configure the same endpoint on the destination before moving")
                session["provider"] = {"ready": True}
                session["dest_cli"]["logged_in"] = True
            except errors.AirshipError as exc:
                session["provider"] = {"ready": False, "code": exc.code, "message": exc.message, "hint": exc.hint}
            flags["model"] = spec.get("model")
        if model_source == "explicit" and "model" not in flags:
            flags["model"] = spec.get("model")
        elif model_source.startswith("tier:"):
            flags["tier"] = model_source.partition(":")[2]
        if "effort" not in flags and spec.get("effort"):
            flags["effort"] = spec["effort"]
        if spec.get("ctx_limit_source") == "explicit" and "ctx_limit" not in flags:
            flags["ctx_limit"] = spec.get("ctx_limit")
        elif (spec.get("ctx_limit_source") or "").startswith("derived:") and "ctx_limit" not in flags:
            flags["ctx_limit_source"] = spec["ctx_limit_source"]
        # resolve() uses the observation only when the destination lands on the same model and provider.
        if opts.get("model") is None and spec.get("context_snapshot"):
            flags["state"] = {"session_id": spec.get("session_id"), "model": spec.get("model"),
                              "provider": spec.get("provider"), "context_snapshot": spec["context_snapshot"]}
        resolve_ctx = ctx
        if not ctx.has("fw") and "fw" not in getattr(ctx, "_loaders", {}):
            from ..context import Ctx
            resolve_ctx = Ctx(cfg=ctx.cfg, host_id=ctx.host_id)
            resolve_ctx.set("fw", Framework.none())
        model_error = None
        try:
            resolved = models.resolve(resolve_ctx, spec.get("role", "agent"), spec["runtime"], flags)
        except errors.AirshipError as e:
            model_error = e
            resolved = {"model": flags.get("model", spec.get("model")), "ctx_limit": flags.get("ctx_limit", spec.get("ctx_limit"))}
        model = resolved.get("model")
        roster = adapter.roster(refresh=opts.get("fresh", False))
        session["model"] = {"value": model, "source": resolved.get("model_source", model_source),
                            "changed": model != spec.get("model"),
                            "invalid": bool(model_error and model_error.code != "invalid_ctx_limit"),
                            "missing": bool(not spec.get("provider") and model and roster and model not in {m.id for m in roster})}
        limit = resolved.get("ctx_limit")
        window = resolved.get("ctx_window", adapter.context_window(model))
        session["ctx_limit"] = {"value": limit, "window": window, "invalid": bool(model_error and model_error.code == "invalid_ctx_limit")}
        if model_error:
            session["resolution_error"] = model_error.message
        facts["session"] = session
        facts["resolved"] = resolved
    if ws.get("root"):
        mapping[ws["root"]] = str(landing)
    facts["dest"]["path_map"] = mapping
    if repo and ws.get("branch") and checkout.branch_holder(repo, ws["branch"]):
        facts["dest"]["branch_rename"] = "branch is checked out elsewhere; a new airship branch will be used"
    if source.get("git", {}).get("lfs") and not git("", "lfs", "version", timeout=5).ok:
        facts["dest"]["lfs_missing"] = True
    for filename, tool in ((".nvmrc", "node"), (".node-version", "node"), (".python-version", "python3")):
        pin = (source.get("ws", {}).get("pins") or {}).get(filename)
        if pin:
            p = util.run(platform.shell_command(tool + " --version"), timeout=10)
            expected = util.version_tuple(pin)
            actual = util.version_tuple(p.out)
            if expected and (not p.ok or actual[:len(expected)] != expected):
                facts["dest"].setdefault("toolchain", []).append(f"{filename} pins {pin}; destination {tool}: {p.out.strip() or 'missing'}")
    facts.setdefault("session", {})["mcp"] = sorted(set(opts.get("source_mcp", [])) - set(opts.get("dest_mcp", [])))
    facts["plan"] = {"session": facts.get("session", {}),
                     "workspace": {**ws, "lands_at": str(landing), "path_map": mapping,
                                   "repo": repo or "new mirror", "carry": ws.get("carry", {"mb": ws.get("carry_mb", 0)})},
                     "deps": [" ".join(j.get("argv", [])) + " (" + j.get("dir", ".") + "/)" for j in ws.get("deps", [])],
                     "stops": [str(p) for p in source.get("shared", {}).get("children", [])],
                     "model": facts.get("session", {}).get("model", {}),
                     "permissions": {"source": spec.get("permission", "ask"), "dest": host.mode}}
    _framework_facts(ctx, facts, "dst", repo or str(Path.home()), [])
    return facts


def have_tips(ctx, ident: dict) -> list[str]:
    repo = checkout.resolve(ctx, ident)
    if not repo:
        return []
    url = ident.get("url")
    if url and checkout.can_reach(url):
        remote = ident.get("upstream_remote")
        if remote:
            git(repo, "fetch", "--quiet", remote, timeout=120)
    heads = [_try(repo, "rev-parse", "--verify", "HEAD")]
    heads += _try(repo, "for-each-ref", "--format=%(objectname)", "refs/heads", "refs/remotes").splitlines()
    return list(dict.fromkeys(h for h in heads if h and _has_commit(repo, h)))[:200]
