"""Managed unit lifecycle. Every launch and respawn uses the same launch builder."""

from __future__ import annotations


import copy
import contextlib
import hashlib
import shutil
import os
import re
import shlex
import sys
import time
import uuid
from importlib import resources
from pathlib import Path
from typing import TYPE_CHECKING

from .. import errors, inventory, paths, store, util, runtimes, transport
from ..runtimes.base import Unsupported
from ..host import tmux, procs, platform
from ..model import (Unit, UnitSpec, LaunchSpec, LaunchPlan, Caps, ROLE_PRESETS,
                     RESERVED_UNIT_NAMES, ROLES, PERMISSION_LABELS, WAIT_CONDITIONS, UNIT_NAME_RE)
from . import state, models, permissions, policy

if TYPE_CHECKING:
    import argparse
    from ..context import Ctx


def _validate_name(name):
    if not isinstance(name, str) or not UNIT_NAME_RE.fullmatch(name):
        raise errors.usage(f"invalid unit name: {name!r}", "invalid_name")
    paths.unit_state(name)
    if name in RESERVED_UNIT_NAMES or name in state.RESERVED_FILES:
        raise errors.usage(f"reserved unit name: {name}", "reserved_name")


def _read_prompt(file):
    try:
        return Path(file).read_text(encoding="utf-8")
    except (OSError, UnicodeError) as e:
        raise errors.usage(f"cannot read prompt: {e}", "invalid_value") from e


def _from_state(st, row=None):
    data = dict(st)
    if row:
        # State is authoritative. Pane identity and attach targets come from this snapshot.
        data.update(server=row.server, socket=row.socket, target=row.target,
                    pane_id=row.pane_id, pane_pid=row.pane_pid)
    data.setdefault("host", inventory.self_id())
    data.setdefault("caps", ROLE_PRESETS.get(data.get("role"), Caps()).to_json())
    if data.get("provider"):
        from .. import secrets
        secrets.available(data["provider"])
    return Unit.from_json(data)


def _state_row(name, st, rows, poll):
    row = rows.get((st.get("socket"), st.get("pane_id")))
    if row and not st.get("in_place") and row.pane_pid != st.get("pane_pid"):
        return None
    if st.get("in_place") and (row is None or row.pane_pid != st.get("pane_pid")):
        if not st.get("move") and not getattr(poll, "dry_run", False):
            from . import history
            with store.locked(store.lock_path(paths.unit_state(name))):
                current = state.get(name)
                if current and current.get("pane_pid") == st.get("pane_pid") and not current.get("move"):
                    history._archive(_from_state(current), poll=poll, reason="adopted pane is gone")
                    if current.get("state") != "stopped":
                        state.update(name, state="stopped")
        return None
    return row


def list_units(role: str | None = None, poll=None) -> list[Unit]:
    from .activity import Poll
    poll = poll or Poll.take()
    rows = {(r.socket, r.pane_id): r for r in poll.rows()}
    states = {n: state.get(n) for n in state.names()}
    for row in poll.rows():
        if row.server == "airship" and row.unit and row.unit not in states:
            t = row.tags
            states[row.unit] = {"name": row.unit, "role": t.get("role", "agent"),
                                "runtime": t.get("runtime") or None, "session_id": t.get("sid") or None,
                                "host": t.get("host") or inventory.self_id(), "dir": t.get("dir") or row.cwd,
                                "origin": t.get("origin", "launched"), "started": int(t.get("started") or 0),
                                "permission": t.get("perm") or "ask", "model": t.get("model") or None,
                                "weight": t.get("weight") or None, "effort": t.get("effort") or None,
                                "pane_id": row.pane_id, "pane_pid": row.pane_pid,
                                "server": row.server, "socket": row.socket, "target": row.target,
                                "tags": {k[4:]: v for k, v in t.items() if k.startswith("tag_")}}
    out = []
    for n, st in states.items():
        if not st or (role is not None and st.get("role", "agent") != role):
            continue
        row = _state_row(n, st, rows, poll)
        out.append(_from_state(st, row))
    return sorted(out, key=lambda u: u.name)


def find(name: str) -> Unit:
    if ":%" in name or name.startswith("%"):
        raise errors.refused("pane is not managed", "not_managed", hint=f"adopt it first: airship adopt {name}")
    st = state.get(name)
    if st:
        from .activity import Poll
        poll = Poll.take()
        rows = {(r.socket, r.pane_id): r for r in poll.rows()}
        return _from_state(st, _state_row(name, st, rows, poll))
    for u in list_units():
        if u.name == name:
            return u
    raise errors.not_found(f"no unit {name}", "unit_not_found")


def _brief(ctx, spec, cwd, caps):
    from ..framework.render import render
    from .. import VERSION
    from ..framework.loader import describe
    from ..repo.identity import identity
    from .notify import _conf
    repo = identity(cwd)
    metadata = spec.worktree or {}
    described = describe(ctx.fw, ctx.cfg)
    mode, _ = permissions.resolve_launch(ctx.host, spec.permission, spec.allow)
    data = {"unit": {**spec.to_json(), "caps": caps.to_json(), "dir": cwd,
                     "unit_dir": str(paths.unit_dir(spec.name)),
                     "handoff_path": str(paths.unit_dir(spec.name) / "handoff.md")},
            "host": {**ctx.host.to_json(), "label": ctx.host.display},
            "hosts": [h.to_json() for h in inventory.hosts(ctx.cfg)],
            "settings": {**ctx.fw.setting_values, **spec.settings},
            "repo": repo, "roles": described.get("roles", []), "tiers": described.get("tiers", []),
            "core": {"version": VERSION}, "operator": "operator", "ctx_limit": spec.ctx_limit,
            "ref": metadata.get("ref") or "", "vars": metadata.get("vars", {}), "parent": spec.parent,
            "permission": {"mode": mode,
                           **{m: mode == m for m in ("ask", "auto", "unattended")}},
            "decisions": {"max_open": _conf(ctx.cfg, "decisions.max_open", 5)},
            "goal": spec.prompt or "", "runtime": {name: name == spec.runtime for name in runtimes.names(include_stub=True)}}
    template = resources.files("airship.data").joinpath("mechanics.md.tmpl").read_text()
    text = render(template, data)
    for section in ([] if spec.brief else ctx.fw.brief):
        if section.for_ and spec.role not in section.for_:
            continue
        if section.when:
            val = data
            for part in section.when.split("."):
                val = val.get(part) if isinstance(val, dict) else None
            if not val:
                continue
        root = section.provenance.base_dir or ctx.fw.path or ""
        text += "\n" + render((Path(root) / section.file).read_text(), data)
    return text + ("\n" + spec.brief if spec.brief else "")


def cmd_framework_show(ctx: Ctx, a: argparse.Namespace) -> dict:
    from ..framework import loader, roles
    from ..context import Ctx
    from ..config import get as config_get
    if not a.render:
        return loader.cmd_framework_show(ctx, a)
    if a.block or a.resolved:
        raise errors.usage("--render cannot be combined with --block or --resolved", "bad_args")
    # Sample launch inputs are deliberately independent of the caller and role resolver.
    # They are reported alongside the brief so authors can reproduce the same launch inputs.
    with loader._read_only_builtins():
        fw = loader._resolve(a.name or loader._raw(ctx.cfg).get("framework", "default"),
                             ctx.cfg, getattr(ctx, "_repo", None))[0]
        preview = Ctx(cfg=ctx.cfg, host_id=ctx.host_id, dry_run=True)
        preview.set("fw", fw)
        preview.set("host", ctx.host)
        from ..model import Caller
        preview.set("caller", Caller())
        # A role-only preview has no task/ref or prepared checkout. Use the current directory
        # and a fixed unit name; never run resolve hooks, allocate counters or write prompts.
        spec = roles.compile_role(preview, a.render, None,
                                  {"_preview": True, "name": "preview", "host": ctx.host_id})
        if not spec.runtime and not (spec.kind == "runner" and spec.worktree.get("runtime_none")):
            spec.runtime = config_get(ctx.cfg, "defaults." + spec.role + "_runtime")
        cwd = str(Path.cwd())
        brief = _brief(preview, spec, cwd, spec.caps)
        # Hook-less launches append skill text; reading it needs no plugin installation.
        if spec.runtime and not runtimes.get(spec.runtime).caps.hooks:
            skill_text = _skill_text(ctx=preview, spec=spec)
            if skill_text:
                brief += "\n" + skill_text
        return {"identity": fw.identity, "role": a.render, "host": ctx.host_id,
                "brief": brief, "inputs": {"name": spec.name, "cwd": cwd,
                "runtime": spec.runtime, "ref": None, "vars": spec.worktree.get("vars", {}), "resolver": "skipped"}}


def _skill_text(ctx, spec):
    return "\n".join((Path(s.dir) / "SKILL.md").read_text()
                     for s in ctx.fw.skills.values()
                     if not s.for_ or spec.role in s.for_ or spec.framework_role in s.for_)


def _skills(ctx, spec, adapter):
    selected = [s for s in ctx.fw.skills.values() if not s.for_ or spec.role in s.for_ or spec.framework_role in s.for_]
    if not selected:
        return None, ""
    if not adapter.caps.hooks:
        return None, _skill_text(ctx, spec)
    digest = hashlib.sha256((ctx.fw.identity + ":" + ",".join(s.name for s in selected)).encode()).hexdigest()
    dest = paths.state_dir() / "plugins" / digest
    with store.locked(store.lock_path(dest)):
        store.write_json(dest / ".claude-plugin" / "plugin.json", {"name": "airship-skills", "version": "1.0.0"})
        for skill in selected:
            if util.safe_name(skill.name) != skill.name:
                raise errors.usage("invalid framework skill name", "invalid_name")
            shutil.copytree(skill.dir, dest / "skills" / skill.name, dirs_exist_ok=True)
    return str(dest), ""


def _plan_files(unit_dir, plan):
    for name, content in plan.files.items():
        dest = Path(name)
        dest = dest if dest.is_absolute() else unit_dir / dest
        if not dest.resolve().is_relative_to(unit_dir.resolve()):
            raise errors.internal("adapter launch file escaped unit directory")
        store.write_text(dest, content)


def _launcher(spec, plan, cwd, env, caps):
    q = shlex.quote
    lines = ["#!/bin/sh", *[f"export {k}={q(str(v))}" for k, v in env.items()],
             f"cd {q(cwd)} || exit 97"]
    argv = plan.argv
    if plan.secret_env:
        argv = paths.self_argv() + ["_provider-exec", next(iter(plan.secret_env.values())), "--", *argv]
    cmd = shlex.join(["direnv", "exec", cwd, *argv] if spec.settings.get("direnv") else argv)
    if plan.stdin:
        cmd += " < " + q(plan.stdin)
    lines += [cmd, "rc=$?", f'echo; echo "[airship: {spec.name} exited ($rc) — airship restart {spec.name}]"']
    lines += ["exit \"$rc\""] if caps.oneshot or not caps.restart else ['exec "${SHELL:-/bin/sh}" -l']
    return "\n".join(lines) + "\n"


def _refuse_shared_worktree(ctx, cwd):
    """Only recorded ownership and a matching live pane can reserve a directory."""
    from .activity import Poll, _EXIT
    poll = Poll.take()
    rows = {(r.socket, r.pane_id): r for r in poll.rows()}
    directory = Path(cwd).expanduser().resolve()
    for name in state.names():
        st = state.get(name) or {}
        if (not st.get("owns_worktree") or not st.get("dir") or
                st.get("state") == "stopped" or st.get("host", ctx.host_id) != ctx.host_id):
            continue
        owned = Path(st["dir"]).expanduser().resolve()
        if not directory.is_relative_to(owned):
            continue
        row = rows.get((st.get("socket"), st.get("pane_id")))
        if not row or row.pane_dead or row.pane_pid != st.get("pane_pid"):
            continue
        # A finished launch can leave its enclosing login shell alive.
        if _EXIT.search(poll.view(row).screen()):
            continue
        owner = f"{ctx.host_id}:{name}"
        raise errors.refused(
            f"working directory {directory} is inside the worktree owned by live unit {owner}",
            "worktree_in_use",
            hint="choose another directory, use --worktree, or pass --allow-shared-worktree",
            details={"owner": owner, "worktree": str(owned), "cwd": str(directory)})


def _launch(ctx, spec, resume, prompt, restarting=False, *, source_handoff=None,
            allow_shared_worktree=True):
    from . import placement
    from ..repo import worktree, checkout
    _validate_name(spec.name)
    if spec.role not in ROLES:
        raise errors.not_found(f"unknown role {spec.role}", "role_not_found")
    caps = copy.deepcopy(spec.caps or ROLE_PRESETS[spec.role])
    if spec.add_caps and spec.role != "agent":
        raise errors.usage("capabilities may be added only to agents")
    try:
        caps = caps.with_added(spec.add_caps)
    except ValueError as e:
        raise errors.usage(str(e)) from e
    if spec.kind == "command" and (caps.inbox or caps.refresh or caps.may_ask or ROLE_PRESETS[spec.role].inbox):
        raise errors.usage("command units cannot have inbox or refresh capabilities")
    if spec.kind not in ("session", "runner", "command"):
        raise errors.usage("invalid process kind", "invalid_value")
    goal = prompt if prompt is not None else spec.prompt
    if goal is None and spec.prompt_file:
        goal = _read_prompt(spec.prompt_file)
    if goal is not None:
        policy.forbid_forgery(goal)
    spec = copy.deepcopy(spec)
    spec.prompt = goal
    sid = resume or spec.resume_id
    adapter = None
    resolved = {}
    caps_reason = None
    if spec.kind != "command" and not (spec.kind == "runner" and (spec.worktree or {}).get("runtime_none")):
        spec.runtime = spec.runtime or ctx.cfg.raw.get("defaults", {}).get(spec.role + "_runtime")
        if not spec.runtime:
            from ..config import get as config_get
            spec.runtime = config_get(ctx.cfg, "defaults." + spec.role + "_runtime")
        if (spec.runtime in runtimes.INTERNAL and spec.runtime not in runtimes.names(include_stub=runtimes.stub_enabled())
                and not (ctx.command in ("tour", "doctor") and spec.settings.get("tour"))):
            raise errors.usage("internal test runtime is disabled", "stub_disabled",
                               hint="set AIRSHIP_TEST=1 for the credential-free stub runtime, or run airship tour")
        adapter = runtimes.get(spec.runtime)
        check = adapter.check()
        if not check.installed:
            raise errors.not_found(f"runtime {spec.runtime} is not installed", "runtime_not_installed")
        if adapter.caps.hooks and adapter.probe().get("hooks_blocked") is True:
            caps.refresh = False
            caps_reason = "runtime settings block session hooks; refresh is unavailable"
            ctx.warn("hooks_unavailable", caps_reason, "ask the administrator to allow per-session hooks")
        recorded = (state.get(spec.name) or {}) if restarting else {}
        recorded = {**recorded, "session_id": sid}
        flags = spec.to_json()
        if restarting and "ctx_limit" not in (recorded.get("pending") or {}):
            flags.pop("ctx_limit", None)
            flags.pop("ctx_limit_source", None)
        elif restarting:
            flags["ctx_limit_source"] = None  # pending input is a new operator choice
        if sid and spec.context_snapshot and not restarting:
            recorded["context_snapshot"] = spec.context_snapshot
        # Exact-session discovery also applies to first adoption and history/move resumes.
        recorded.setdefault("model", spec.model)
        recorded.setdefault("provider", spec.provider)
        flags["state"] = recorded
        resolved = models.resolve(ctx, spec.role, spec.runtime, flags)
        for key in ("model", "effort", "ctx_limit", "provider"):
            setattr(spec, key, resolved.get(key))
        spec.ctx_limit_source = resolved.get("ctx_limit_source")
        if not sid or any(getattr(spec, k) != recorded.get(k) for k in ("model", "provider")):
            recorded.pop("context_snapshot", None)
        spec.context_snapshot = recorded.get("context_snapshot")
        if spec.provider:
            from . import providers
            providers.require(ctx, spec.runtime, spec.provider, spec.model)
        elif check.logged_in is False:
            raise errors.refused(f"runtime {spec.runtime} is logged out", "runtime_logged_out")
    else:
        spec.runtime = None
    requirements = (spec.worktree or {}).get("requires", {}).get("commands", {})
    for command, requirement in requirements.items():
        requirement = requirement if isinstance(requirement, dict) else {}
        roles = requirement.get("for_roles", [])
        if roles and spec.framework_role not in roles and spec.role not in roles:
            continue
        if not util.run(requirement.get("check") or [command, "--version"], timeout=10).ok:
            raise errors.refused(f"required command is unavailable: {command}", "requirement_missing",
                                 hint=requirement.get("remedy"))
    mode = permissions.effective_mode(ctx.host, spec.permission)
    if (spec.worktree or {}).get("requires_unattended") == "required" and mode != "unattended":
        raise errors.refused("role requires Full Access permission mode", "needs_unattended")
    mode, allow = permissions.resolve_launch(ctx.host, spec.permission, spec.allow)
    degraded = None
    srv = tmux.managed(ctx.cfg)
    lock = paths.unit_state(spec.name)
    with (contextlib.nullcontext() if restarting else store.locked(paths.state_dir() / "placement.lock")), store.locked(store.lock_path(lock)):
        previous = state.get(spec.name)
        replacing_adopted = bool(source_handoff and previous and previous.get("in_place"))
        if not restarting and ((previous and not replacing_adopted) or srv.has_session(spec.name)):
            raise errors.refused(f"{spec.name} already exists", "already_exists")
        if previous and previous.get("move") and restarting:
            refuse_if_moving(_from_state(previous))
        if not restarting:
            cap = placement.capacity(ctx, ctx.host_id)
            missing = set((spec.worktree or {}).get("needs", {}).get("host_tags", [])) - set(cap.tags)
            if missing:
                raise placement._capacity_error(ctx, ctx.host_id, spec.role, cap,
                                                "missing host tags: " + ", ".join(sorted(missing)))
            # A move's reservation is consumed by this very launch.
            matching = [r for r in placement._reservations() if r.get("name") == spec.name and r.get("move_id") == spec.settings.get("move_id")]
            cap.reserved -= len(matching)
            cap.heavy_used -= sum(r.get("weight") == "heavy" for r in matching)
            why = placement.fits(cap, spec.role, spec.weight)
            if why and not replacing_adopted:
                raise placement._capacity_error(ctx, ctx.host_id, spec.role, cap, why)
        if restarting:
            cwd, owns = spec.cwd or previous.get("dir"), bool(previous.get("owns_worktree"))
        else:
            opts = {**(spec.worktree or {}), "name": spec.name, "cwd": spec.cwd,
                    "worktree": spec.worktree, "repo": spec.cwd}
            cwd, owns = worktree.prepare(ctx, spec.cwd_strategy, opts)
        cwd = str(Path(cwd).expanduser().resolve())
        if not Path(cwd).is_dir():
            raise errors.usage(f"working directory does not exist: {cwd}", "invalid_value")
        if not restarting and spec.cwd_strategy != "worktree" and not allow_shared_worktree:
            _refuse_shared_worktree(ctx, cwd)
        spec.cwd = cwd
        ud = paths.unit_dir(spec.name)
        ud.mkdir(parents=True, exist_ok=True, mode=0o700)
        for leaf in ("prompts", "logs"):
            (ud / leaf).mkdir(exist_ok=True)
        from ..framework.exec import _airship_bin
        env = {"PATH": os.environ.get("PATH", platform.base_path()), "AIRSHIP_UNIT": spec.name, "AIRSHIP_HOME": str(paths.home()), "AIRSHIP_HOST": ctx.host_id,
               "AIRSHIP_BIN": _airship_bin(), "AIRSHIP_UNIT_DIR": str(ud),
               "AIRSHIP_FORWARDED": "0", "AIRSHIP_CALLER": "",
               "AIRSHIP_SPEC": str(ud / "spec.json"), "AIRSHIP_FRAMEWORK": spec.framework or ctx.fw.identity,
               "AIRSHIP_FRAMEWORK_DIR": (spec.worktree or {}).get("framework_dir") or ctx.fw.path or "",
               "AIRSHIP_PARENT": spec.parent or "", "AIRSHIP_MODE": mode}
        env.update({str(k): str(v) for k, v in spec.settings.get("env", {}).items()})
        env["AIRSHIP_ACCESS"] = allow.get("access", "write")
        env["AIRSHIP_LAUNCH_ID"] = uuid.uuid4().hex
        if restarting or sid:
            env["AIRSHIP_RESUME"] = "1"
        if adapter and spec.kind == "session" and sid and restarting and not adapter.transcript(sid, cwd):
            if (previous.get("pending") or {}).get("apply") == "idle" and ctx.command != "restart":
                raise errors.refused("restart needed: the conversation transcript is unavailable; unit left running", "not_adoptable")
            # A session that never got a first message has nothing to resume; the runtime would exit.
            ctx.warn("session_missing", f"session {sid} has no transcript; started a fresh session")
            sid = None
        brief = _brief(ctx, spec, cwd, caps)
        skills_dir, skill_text = _skills(ctx, spec, adapter) if adapter else (None, "")
        if skill_text:
            brief += "\n" + skill_text
        settings = None
        if adapter and spec.kind == "session":
            ls = LaunchSpec(unit=spec.name, role=spec.role, cwd=cwd, unit_dir=str(ud), model=spec.model,
                            effort=spec.effort, ctx_limit=spec.ctx_limit, permission=mode,
                            provider=providers.get(ctx, spec.provider) if spec.provider else None,
                            allow=list(allow.get("bash", [])), brief=brief, prompt=goal,
                            session_id=sid or (str(uuid.uuid4()) if adapter.caps.session_id_at_launch else None),
                            resume_id=sid, hooks=adapter.caps.hooks, env=env, skills_dir=skills_dir,
                            extra_dirs=list(allow.get("write_dirs", [])))
            if adapter.caps.hooks:
                settings = adapter.hook_settings(ls, paths.self_argv() + ["hook", adapter.name])
            degraded = None
            try:
                plan = adapter.resume(ls) if sid else adapter.launch(ls)
            except Unsupported as e:
                degraded = str(e)
                mode = ls.permission = "ask"
                plan = adapter.resume(ls) if sid else adapter.launch(ls)
                ctx.warn("permissions_degraded", degraded)

        else:
            plan = LaunchPlan(argv=list(spec.argv))
        if spec.kind == "runner":
            if not spec.run:
                raise errors.usage("runner executable is required")
            plan = LaunchPlan(argv=([sys.executable, spec.run] if spec.run.endswith(".py") else [spec.run]), session_id=sid)
        if not plan.argv:
            raise errors.usage("command argv is required")
        if (restarting and spec.kind == "session" and (previous.get("pending") or {}).get("apply") == "idle"
                and ctx.command != "restart" and plan.session_id != sid):
            raise errors.refused("restart needed: the runtime did not preserve the conversation; unit left running", "not_adoptable")
        # Finish rendering and adapter validation before any source handoff.
        script_text = _launcher(spec, plan, cwd, {**env, **plan.env, "AIRSHIP_MODE": mode}, caps)
        store.write_text(ud / "brief.md", brief)
        if settings:
            store.write_json(ud / "settings.json", settings)
        _plan_files(ud, plan)
        env.update(plan.env)
        env["AIRSHIP_MODE"] = mode
        script = ud / "launch.sh"
        store.write_text(script, script_text, mode=0o700)
        spec.framework = spec.framework or ctx.fw.identity
        spec.resume_id = sid
        metadata = spec.worktree or {}
        if spec.kind == "runner" and (not spec.prompt_file or goal is not None):
            spec.prompt_file = str(ud / "prompts" / "task.md")
            if not restarting or not Path(spec.prompt_file).exists():
                store.write_text(spec.prompt_file, goal or "")
        from ..repo.identity import identity
        repo = identity(cwd)
        if source_handoff:
            source_handoff()
            previous = None
        store.write_json(ud / "spec.json", {**spec.to_json(), "unit": spec.name, "mode": mode,
                                            "ref": metadata.get("ref"), "flags": metadata.get("flags", {}),
                                            "vars": metadata.get("vars", {}), "repo": repo,
                                            "branch": metadata.get("branch"), "base": metadata.get("base"),
                                            "owns_worktree": owns,
                                            "model_source": resolved.get("sources", {}).get("model", spec.model_source),
                                            "ctx_limit_source": resolved.get("sources", {}).get("ctx_limit", spec.ctx_limit_source)})
        started = util.now()
        st = {**(previous or {}), **spec.to_json(), "caps": caps.to_json(), "host": ctx.host_id,
              "permission": mode, "permission_read_only": env["AIRSHIP_ACCESS"] == "read", "permission_source": "unit" if spec.permission else "host",
              "dir": cwd, "owns_worktree": owns, "session_id": plan.session_id or sid,
              "started": started, "state": "starting", "phase": "", "exit": None,
              "ctx_tokens": None, "ctx_window": resolved.get("ctx_window"), "window_source": resolved.get("window_source"), "in_place": False,
              "host_permission": ctx.host.mode, "model_warning": resolved.get("model_warning"),
              "launch_id": env["AIRSHIP_LAUNCH_ID"],
              "provider_launch": {"argv": list(plan.argv), "provider": spec.provider, "runtime": spec.runtime,
                                  "launch_id": env["AIRSHIP_LAUNCH_ID"]} if plan.secret_env else None,
              "permissions_degraded": degraded,
              "model_source": resolved.get("sources", {}).get("model"),
              "ctx_limit_source": resolved.get("sources", {}).get("ctx_limit"),
              "pending": None, "exited_seen": None, "restart_giveup": False, "caps_reason": caps_reason, "hooks_disabled": bool(caps_reason)}
        if not previous or any(previous.get(k) != st.get(k) for k in ("session_id", "model", "provider")):
            st["context_snapshot"] = spec.context_snapshot if st.get("session_id") == sid else None
        st.setdefault("origin", "launched")
        if getattr(ctx, "_airship_restart_expected", None) and st.get("restart_times"):
            st["restart_times"] = [*st["restart_times"][:-1], started]
        # Persist before spawning: a hook can run as soon as new-session returns.
        state.update(spec.name, **{k: v for k, v in st.items() if k != "name"})
        argv = [platform.login_shell(), "-l", "-c", "exec /bin/sh " + shlex.quote(str(script))]
        tags = {"unit": spec.name, "role": spec.role, "runtime": spec.runtime or "", "sid": st["session_id"] or "",
                "started": str(started), "dir": cwd, "origin": st["origin"], "host": ctx.host_id,
                "perm": mode, "framework": spec.framework, "parent": spec.parent or "",
                "model": spec.model or "", "effort": spec.effort or "", "weight": spec.weight or "",
                **{"tag_" + k: str(v) for k, v in spec.tags.items()}}
        try:
            if restarting and srv.has_session(spec.name):
                original = srv.pane(previous.get("pane_id"))
                if not original or original.pane_pid != previous.get("pane_pid"):
                    raise errors.refused("unit pane was replaced", "not_managed")
                srv.respawn(previous.get("pane_id") or spec.name, argv, cwd=cwd, env=env)
                row = srv.pane(previous.get("pane_id"))
                if row is None:
                    raise errors.internal("respawned pane disappeared")
                srv.set_tags(row.pane_id, tags)
            else:
                srv.ensure()
                row = srv.new_session(spec.name, argv, cwd=cwd, env=env,
                                      window_name=spec.runtime or "command", tags=tags)
            srv.set_window_opts(row.target, {"remain-on-exit": "on", "automatic-rename": "off",
                                             "remain-on-exit-format": f"[airship: {spec.name} stopped — airship restart {spec.name}]"})
            state.update(spec.name, server=row.server, socket=row.socket, target=row.target,
                         pane_id=row.pane_id, pane_pid=row.pane_pid)
        except BaseException:
            if previous:
                store.write_json(lock, previous)
            else:
                state.delete(spec.name)
            raise
        for r in ([] if restarting else placement._reservations()):
            if r.get("name") == spec.name and r.get("move_id") == spec.settings.get("move_id"):
                placement.release_reservation(ctx, ctx.host_id, r["id"])
    checkout.register(cwd)
    return _from_state(state.get(spec.name), row)


def _lookup(ctx, name):
    if not ctx.dry_run:
        return find(name)
    from .activity import Poll
    poll = Poll.take()
    poll.dry_run = True
    for u in list_units(poll=poll):
        if u.name == name:
            return u
    if ":%" in name:
        raise errors.refused("pane is not managed", "not_managed")
    raise errors.not_found(f"no unit {name}", "unit_not_found")


def _preview_start(ctx, spec, resume, prompt):
    _validate_name(spec.name)
    if spec.role not in ROLES:
        raise errors.not_found(f"unknown role {spec.role}", "role_not_found")
    if state.get(spec.name) or tmux.managed(ctx.cfg).has_session(spec.name):
        raise errors.refused(f"{spec.name} already exists", "already_exists")
    text = prompt if prompt is not None else spec.prompt
    if text is None and spec.prompt_file:
        text = _read_prompt(spec.prompt_file)
    if text is not None:
        policy.forbid_forgery(text)
    caps = copy.deepcopy(spec.caps or ROLE_PRESETS[spec.role])
    if spec.add_caps and spec.role != "agent":
        raise errors.usage("capabilities may be added only to agents")
    try:
        caps = caps.with_added(spec.add_caps)
    except ValueError as e:
        raise errors.usage(str(e)) from e
    mode, _ = permissions.resolve_launch(ctx.host, spec.permission, spec.allow)
    runtime = spec.runtime
    if spec.kind != "command" and not runtime and not (spec.kind == "runner" and (spec.worktree or {}).get("runtime_none")):
        from ..config import get as config_get
        runtime = config_get(ctx.cfg, "defaults." + spec.role + "_runtime")
    if spec.provider and runtime:
        models.resolve(ctx, spec.role, runtime, spec.to_json())
    cwd = str(Path(spec.cwd or paths.default_cwd()).expanduser().resolve())
    owns = spec.cwd_strategy == "worktree"
    if owns:
        from ..repo.identity import identity
        cwd = str(paths.worktrees_dir() / util.safe_name(identity(cwd).get("name")) / spec.name)
    elif spec.cwd_strategy == "none":
        cwd = str(paths.unit_dir(spec.name))
    return Unit(name=spec.name, host=ctx.host_id, role=spec.role, caps=caps, runtime=runtime,
                kind=spec.kind, socket=tmux.managed(ctx.cfg).socket_path, target=spec.name + ":0",
                session_id=resume or spec.resume_id, dir=cwd, model=spec.model, provider=spec.provider, effort=spec.effort,
                ctx_limit=spec.ctx_limit, permission=mode, weight=spec.weight, tier=spec.tier,
                parent=spec.parent, tags=dict(spec.tags), framework=spec.framework or ctx.fw.identity)


def start(ctx, spec: UnitSpec, *, resume: str | None = None, prompt: str | None = None,
          allow_shared_worktree: bool | None = None) -> Unit:
    """Launch a unit; explicit start folder choices pass allow_shared_worktree=False.

    None identifies internal lifecycle callers, which retain workspace semantics.
    """
    from . import placement
    want = ctx.host_id if ctx.forwarded else spec.host
    if want and want != ctx.host_id:
        tags = (spec.worktree or {}).get("needs", {}).get("host_tags", [])
        host = placement.place(ctx, spec.role, spec.weight, want=want, need_tags=tags,
                               prefer=_affinity_hosts(ctx, spec))
        if not inventory.is_local(ctx.cfg, host):
            if spec.framework_role and not ctx.dry_run:
                from ..framework import loader
                loader.sync(ctx.cfg, host)
            argv = _remote_start_argv(spec, resume, prompt, allow_shared_worktree=allow_shared_worktree)
            cut = argv.index("--") if "--" in argv else len(argv)
            argv[cut:cut] = ["--json"] + (["--dry-run"] if ctx.dry_run else [])
            env = transport.call(ctx.cfg, host, argv)
            if not env.ok:
                raise errors.AirshipError.from_json(env.error, data=env.data)
            ctx._airship_remote_start = env.data
            return Unit.from_json(env.data["unit"])
    spec = copy.deepcopy(spec)
    spec.host = ctx.host_id
    if ctx.dry_run:
        unit = _preview_start(ctx, spec, resume, prompt)
        if spec.cwd_strategy != "worktree" and allow_shared_worktree is False:
            _refuse_shared_worktree(ctx, unit.dir)
        return unit
    return _launch(ctx, spec, resume, prompt, allow_shared_worktree=allow_shared_worktree is not False)


def _affinity_hosts(ctx, spec):
    branch = (spec.worktree or {}).get("affinity", {}).get("worktree_branch")
    if not branch:
        return []
    from ..repo import checkout
    from ..repo.identity import identity
    ident = identity(spec.cwd or paths.default_cwd())
    preferred = []
    for host in inventory.hosts(ctx.cfg):
        if inventory.is_local(ctx.cfg, host.id):
            repo = checkout.resolve(ctx, ident)
            if repo and checkout.branch_holder(repo, branch):
                preferred.append(host.id)
        else:
            result = transport.call(ctx.cfg, host.id, ["repo", "ls", "--json"])
            if result.ok and any(row.get("branch") == branch and
                    checkout._same_repo(row.get("identity", {}), ident) for row in result.data.get("repos", [])):
                preferred.append(host.id)
    return preferred


def _remote_start_argv(spec, resume, prompt, *, allow_shared_worktree=None):
    metadata = spec.worktree or {}
    if spec.kind == "command":
        argv = ["lane", "run", spec.name]
    elif spec.framework_role and spec.caps and spec.caps.oneshot and allow_shared_worktree is None:
        argv = ["lane", spec.framework_role]
        if metadata.get("ref"):
            argv.append(str(metadata["ref"]))
        argv += ["--name", spec.name]
        for k, v in metadata.get("flags", {}).items():
            if v is True:
                argv += ["--" + k]
            elif v not in (None, False):
                argv += ["--" + k, ",".join(map(str, v)) if isinstance(v, list) else str(v)]
    else:
        argv = ["start", spec.name, "--role", spec.framework_role or spec.role]
        if resume or spec.resume_id:
            argv += ["--resume", resume or spec.resume_id]
        if spec.add_caps:
            argv += ["--cap", ",".join("+" + c for c in spec.add_caps)]
    if argv[0] == "start" and allow_shared_worktree is not False:
        argv += ["--allow-shared-worktree"]
    for key, flag in (("runtime", "--runtime"), ("provider", "--provider"), ("model", "--model"), ("effort", "--effort"),
                      ("ctx_limit", "--ctx-limit"), ("tier", "--tier"), ("weight", "--weight"),
                      ("permission", "--permissions")):
        value = getattr(spec, key)
        if value is not None and (spec.kind != "command" or key == "weight"):
            argv += [flag, str(value)]
    if not spec.framework_role or allow_shared_worktree is not None:
        if spec.cwd:
            argv += ["--cwd", spec.cwd]
        if spec.cwd_strategy == "worktree":
            argv += ["--worktree"]
            for key in ("base", "branch"):
                if metadata.get(key):
                    argv += ["--" + key, metadata[key]]
    goal = prompt if prompt is not None else spec.prompt
    if goal is None and spec.prompt_file:
        goal = _read_prompt(spec.prompt_file)
    if metadata.get("start_idle"):
        argv += ["--idle"]
        if spec.framework_role and spec.cwd and allow_shared_worktree is None:
            argv += ["--cwd", spec.cwd]
            if spec.cwd_strategy == "worktree":
                argv += ["--worktree"]
                for key in ("base", "branch"):
                    if metadata.get(key):
                        argv += ["--" + key, metadata[key]]
    elif goal is not None and spec.kind != "command":
        policy.forbid_forgery(goal)
        argv += ["--prompt", goal]
    if not spec.framework_role:
        for k, v in spec.tags.items():
            argv += ["--tag", k + "=" + str(v)]
        if spec.kind != "command":
            for k, v in spec.settings.items():
                argv += ["--set", k + "=" + str(v)]
    if spec.kind == "command":
        argv += ["--", *spec.argv]
    return argv


def _server(u):
    return tmux.Server(path=u.socket) if u.server == "airship" else tmux.ForeignServer(u.server, u.socket)


def _agent_pids(u, poll):
    from .activity import _runtime
    row = next((r for r in poll.rows() if r.socket == u.socket and r.pane_id == u.pane_id and r.pane_pid == u.pane_pid), None)
    if not row:
        return []
    if u.in_place:
        pv = poll.view(row)
        _, p = _runtime(pv)
        return [x["pid"] for x in procs.proc_tree(p["pid"], poll.procs)] if p else []
    return [p["pid"] for p in procs.proc_tree(row.pane_pid or 0, poll.procs)]


def stop(ctx, name: str) -> dict:
    if ctx.dry_run:
        u = _lookup(ctx, name)
        refuse_if_moving(u)
        return {"unit": u.id, "history_id": None}
    from . import history
    from .activity import Poll
    with store.locked(store.lock_path(paths.unit_state(name))):
        u = find(name)
        refuse_if_moving(u)
        rec = history.archive(u, reason="stopped")
        remaining = procs.kill_pids(list(reversed(_agent_pids(u, Poll.take()))))
        if remaining:
            raise errors.not_ready("processes are still running", "busy", details={"pids": remaining})
        state.update(name, state="stopped", phase="", exited_seen=util.now())
        return {"unit": u.id, "history_id": rec.id}


def restart(ctx, name: str, *, message: str | None = None, fresh: bool = False) -> dict:
    if message is not None:
        policy.forbid_forgery(message)
    if ctx.dry_run:
        u = _lookup(ctx, name)
        refuse_if_moving(u)
        if u.in_place:
            raise errors.refused("adopted in place: reparent to restart", "not_adoptable")
        return {"unit": u.id, "session_id": None if fresh else u.session_id, "resumed": bool(u.session_id and not fresh)}
    with store.locked(store.lock_path(paths.unit_state(name))):
        u = find(name)
        refuse_if_moving(u)
        if u.in_place:
            raise errors.refused("adopted in place: reparent to restart", "not_adoptable")
        current = state.get(name) or {}
        expected = getattr(ctx, "_airship_restart_expected", {})
        if any(current.get(k) != v for k, v in expected.items()):
            raise errors.not_ready("unit changed before tick restart", "busy")
        raw = store.read_json(paths.unit_dir(name) / "spec.json", {})
        spec = UnitSpec.from_json({**raw, "name": name, "cwd": u.dir})
        applying = getattr(ctx, "_airship_apply_expected", None)
        if applying or ((current.get("pending") or {}).get("apply") == "idle" and ctx.command != "restart"):
            if applying and any(current.get(k) != v for k, v in applying.items()):
                raise errors.not_ready("unit changed before pending apply", "busy")
            from . import delivery
            _, pv = delivery._view(u)
            why = delivery.ready(u, pv)
            if why:
                raise errors.not_ready(f"unit is {why}", delivery._REASONS.get(why, "busy"))
            if u.kind == "session" and (not u.runtime or spec.kind != "session" or spec.runtime != u.runtime
                    or not u.session_id or not runtimes.get(u.runtime).caps.idle_resume
                    or not runtimes.get(u.runtime).transcript(u.session_id, u.dir)):
                raise errors.refused("restart needed: the conversation cannot be resumed safely; unit left running", "not_adoptable")
        pending = current.get("pending") or {}
        for k in ("model", "effort", "ctx_limit", "provider"):
            if k in pending:
                setattr(spec, k, pending[k])
        # A host policy can tighten below the request stored at the previous launch.
        if spec.permission:
            from ..model import PERMISSION_MODES
            spec.permission = min((spec.permission, ctx.host.mode), key=PERMISSION_MODES.index)
        sid = None if fresh else u.session_id
        spec.resume_id = sid
        spec.prompt = None
        spec.prompt_file = None if spec.kind != "runner" else raw.get("prompt_file")
        if ctx.command == "restart":
            state.update(name, restart_times=[])
        new = _launch(ctx, spec, sid, None, restarting=True)
    result = {"unit": new.id, "session_id": new.session_id, "resumed": bool(sid) and new.session_id == sid}
    if message is not None:
        from . import delivery
        end = util.monotonic() + 120
        while True:
            try:
                delivery.send(ctx, name, message)
                break
            except errors.AirshipError as e:
                if e.kind != "not_ready" or e.code == "not_submitted":
                    raise
                if util.monotonic() >= end:
                    result["message"] = delivery.send(ctx, name, message, queue=True)["result"]
                    break
                util.sleep(min(1, end - util.monotonic()))
    return result


def close(ctx, name: str) -> dict:
    if ctx.dry_run:
        from ..model import HistoryRecord
        u = _lookup(ctx, name)
        refuse_if_moving(u)
        return {"history": HistoryRecord(id="h-" + hashlib.sha256(u.id.encode()).hexdigest()[:12], host=u.host,
                    name=u.name, role=u.role, runtime=u.runtime, cwd=u.dir, session_id=u.session_id,
                    resumable=bool(u.session_id or u.kind != "session")).to_json()}
    from . import history
    with store.locked(store.lock_path(paths.unit_state(name))):
        u = find(name)
        refuse_if_moving(u)
        return {"history": history.close(u).to_json()}


def _remap(value, old, new):
    if isinstance(value, str):
        return value.replace(str(old), str(new))
    if isinstance(value, list):
        return [_remap(v, old, new) for v in value]
    if isinstance(value, dict):
        return {k: _remap(v, old, new) for k, v in value.items()}
    return value


def rename(ctx, name: str, new: str) -> Unit:
    _validate_name(new)
    if ctx.dry_run:
        u = _lookup(ctx, name)
        refuse_if_moving(u)
        if new != name and (state.get(new) or tmux.managed(ctx.cfg).has_session(new)):
            raise errors.refused(f"{new} already exists", "already_exists")
        return Unit.from_json({**u.to_json(), "name": new, "target": u.target if u.in_place else new + ":0"})
    locks = sorted([paths.unit_state(name), paths.unit_state(new)], key=str)
    with store.locked(paths.state_dir() / "placement.lock"), store.locked(store.lock_path(locks[0])), store.locked(store.lock_path(locks[1])):
        u = find(name)
        refuse_if_moving(u)
        if name == new:
            return u
        if state.get(new) or tmux.managed(ctx.cfg).has_session(new) or paths.unit_dir(new).exists():
            raise errors.refused(f"{new} already exists", "already_exists")
        old_dir, new_dir = paths.unit_dir(name), paths.unit_dir(new)
        srv = _server(u)
        if not u.in_place and srv.has_session(name):
            srv.rename_session(name, new)
        if old_dir.exists():
            old_dir.rename(new_dir)
        state.rename(name, new)
        state.mutate(new, lambda st: st.update(aliases=list(dict.fromkeys([*st.get("aliases", []), name]))))
        state.mutate(new, lambda st: _remap(st, old_dir, new_dir))
        state.update(new, target=u.target if u.in_place else f"{new}:0")
        raw = store.read_json(new_dir / "spec.json", None)
        if raw:
            raw = _remap(raw, old_dir, new_dir)
            raw["name"] = new
            store.write_json(new_dir / "spec.json", raw)
        # The still-running wrapper holds the old name; state and pane tags are authoritative.
        if u.pane_id:
            if u.in_place:
                tmux.AdoptedPane(srv, u.pane_id).set_tags({"unit": new})
            else:
                srv.set_tags(u.pane_id, {"unit": new})
        with store.locked(paths.decisions_dir() / ".lock"):
            for file in paths.decisions_dir().glob("d-*.json"):
                d = store.read_json(file, {})
                if d.get("asker", {}).get("unit") == name:
                    d["asker"]["unit"] = new
                    store.write_json(file, d)
    return find(new)


def set_auto(ctx, name: str, on: bool) -> dict:
    if ctx.dry_run:
        u = _lookup(ctx, name)
        refuse_if_moving(u)
        return {"unit": u.id, "auto": bool(on)}
    with store.locked(store.lock_path(paths.unit_state(name))):
        u = find(name)
        refuse_if_moving(u)
        state.update(name, auto=bool(on))
        return {"unit": u.id, "auto": bool(on)}


def _snapshot(name, poll=None):
    from .activity import Poll, unit_activity
    from . import decisions
    poll = poll or Poll.take()
    u = next((u for u in list_units(poll=poll) if u.name == name), None)
    if not u:
        raise errors.not_found(f"no unit {name}", "unit_not_found")
    row = next((r for r in poll.rows() if r.socket == u.socket and r.pane_id == u.pane_id), None)
    pv = poll.view(row) if row else None
    asks = [d for d in decisions.open_() if d.asker.get("unit") == name]
    act, obs = unit_activity(u, pv, state.get(name) or {}, asks)
    return u, pv, act, obs


def wait_until(ctx, name: str, until: str, timeout: float) -> dict:
    from . import delivery, decisions
    if until not in WAIT_CONDITIONS or timeout < 0:
        raise errors.usage("invalid wait condition or timeout", "invalid_value")
    began = time.monotonic()
    while True:
        u, pv, act, obs = _snapshot(name)
        met = {"idle": act.activity == "idle", "ready": bool(pv) and act.activity == "idle" and not delivery.ready(u, pv),
               "exited": act.activity in ("stopped", "done", "failed"),
               "needs_you": act.activity == "needs_you",
               "answered": not any(d.asker.get("unit") == name for d in decisions.open_())}[until]
        result = {"unit": u.id, "until": until, "met": bool(met), "activity": act.activity,
                  "waited_s": round(time.monotonic() - began, 3)}
        if met:
            return result
        if time.monotonic() - began >= timeout:
            raise errors.not_ready("wait timed out", "timeout", data=result)
        ctx.emit({"type": "waiting", **result})
        util.sleep(min(2, max(0, timeout - (time.monotonic() - began))))


def _pane_ref(name, poll):
    parts = name.rsplit(":", 1)
    row = next((r for r in poll.rows() if r.pane_id == parts[-1] and
                (len(parts) == 1 or r.server == parts[0])), None)
    if not row:
        raise errors.not_found(f"no pane {name}", "pane_not_found")
    return row


def peek(ctx, name: str, lines: int = 40, escapes: bool = False) -> dict:
    from .activity import Poll, pane_activity
    if not 1 <= lines <= 2000:
        raise errors.usage("lines must be between 1 and 2000", "invalid_value")
    poll = Poll.take()
    is_pane = ":%" in name or name.startswith("%")
    if is_pane:
        row = _pane_ref(name, poll)
        ident = name
    else:
        u = next((u for u in list_units(poll=poll) if u.name == name), None)
        if u is None:
            raise errors.not_found(f"no unit {name}", "unit_not_found")
        row = next((r for r in poll.rows() if r.socket == u.socket and r.pane_id == u.pane_id), None)
        ident = u.id
    text = ""
    if row:
        srv = poll.servers.get(row.socket) or (tmux.Server(path=row.socket) if row.server == "airship" else tmux.ForeignServer(row.server, row.socket))
        text = srv.capture(row.pane_id, lines=lines, escapes=True)
        from .activity import _ANSI
        pv = poll.view(row)
        pv._screens[True], pv._screens[False] = text, _ANSI.sub("", text)
        if not escapes:
            text = pv._screens[False]
    if is_pane:
        act, _ = pane_activity(pv)
    else:
        _, _, act, _ = _snapshot(name, poll)
    return {"unit": ident, "host": ctx.host_id, "target": row.target if row else None,
            "activity": act.activity, "lines": text.splitlines()[-lines:], "captured_at": util.now()}


def show(ctx, name: str) -> dict:
    from . import history, decisions
    from .status import unit_json
    u, pv, act, obs = _snapshot(name)
    ud = paths.unit_dir(name)
    st = state.get(name) or {}
    return {"exit": pv.row.dead_status if pv and pv.row.pane_dead else st.get("exit"),
            "finished": st.get("exited_seen"), "unit": unit_json(u, act, obs), "spec": store.read_json(ud / "spec.json", {}),
            "decisions": [decisions._public(d) for d in decisions.open_() if d.asker.get("unit") == name],
            "exec": store.read_json(ud / "exec.json", {}), "result": store.read_json(ud / "result.json", None),
            "paths": {"unit_dir": str(ud), "state": str(paths.unit_state(name)), "handoff": str(ud / "handoff.md"),
                      "log": str(ud / "logs")},
            "history": [r.to_json() for r in history.records(limit=5, name=name)]}


def refuse_if_moving(u: Unit) -> None:
    lease = state.leased(u.name)
    if lease:
        raise errors.not_ready(f"{u.name} is moving", "unit_moving", details=lease,
                               hint=f"airship move wait {lease['move_id']}")
    active = (state.get(u.name) or {}).get("delivery_claim") or {}
    if active and util.now_f() - active.get("at", 0) < 120:
        raise errors.not_ready("input delivery is still in progress", "busy")


def _pairs(values):
    out = {}
    for s in values or []:
        k, sep, v = s.partition("=")
        if not sep or not k:
            raise errors.usage("expected key=value")
        out[k] = v
    return out


def preflight(ctx, u) -> list[dict]:
    """Check rows for a planned launch (`--dry-run`): runtime installed and logged in, a free slot."""
    from . import placement
    rows = []
    if u.runtime:
        try:
            check = runtimes.get(u.runtime).check()
        except errors.AirshipError as exc:
            check = None
            rows.append({"id": "runtime", "level": "fail", "title": f"{u.runtime}: {exc.message}", "remedy": exc.hint})
        if check is not None:
            rows.append({"id": "runtime.installed", "level": "pass" if check.installed else "fail",
                         "title": f"{u.runtime} {check.version or ''} installed" if check.installed else f"{u.runtime} is not installed",
                         "detail": check.path or "", "remedy": None if check.installed else (check.remedy or f"install {u.runtime}")})
            if check.installed:
                level = "pass" if check.logged_in else "fail" if check.logged_in is False else "info"
                title = {True: "logged in", False: "not logged in", None: "login state unknown"}[check.logged_in]
                rows.append({"id": "runtime.login", "level": level, "title": f"{u.runtime} {title}", "remedy": None if check.logged_in else check.remedy})
    try:
        cap = placement.capacity(ctx, u.host or ctx.host_id)
        why = placement.fits(cap, u.role, u.weight)
        rows.append({"id": "slot", "level": "fail" if why else "pass",
                     "title": f"{u.host}: {why}" if why else f"slot available ({cap.used + cap.reserved}/{cap.slots} used)",
                     "detail": {"host": u.host, "capacity": cap.to_json()},
                     "remedy": placement._remedy(ctx, u.role, why) if why else None})
    except errors.AirshipError as exc:
        rows.append({"id": "slot", "level": "fail", "title": exc.message, "remedy": exc.hint})
    return rows


def dry_run_result(ctx, result: dict, u) -> dict:
    """Mark a `--dry-run` start result and attach its preflight rows."""
    if ctx.dry_run and not result.get("dry_run"):
        result["dry_run"] = True
        result["preflight"] = preflight(ctx, u)
    return result


def _start_result(ctx, u):
    from .status import unit_json
    from ..model import Activity, Observation
    remote = getattr(ctx, "_airship_remote_start", None)
    if remote and remote.get("unit", {}).get("id") == u.id:
        return remote
    st = state.get(u.name) or {}
    result = {"unit": unit_json(u, Activity("starting"), Observation(session_id=u.session_id)),
              "attach": f"airship attach {u.id}",
              "permissions": {"mode": u.permission, "label": PERMISSION_LABELS[u.permission],
                              "explanation": "Host permission policy applies to this unit.",
                              "undo": f"airship host set {u.host} --permissions ask"},
              "resolved": {k: st.get(k) for k in ("model", "effort", "ctx_limit", "provider")} |
                          {"sources": {"model": st.get("model_source"), "ctx_limit": st.get("ctx_limit_source")}}}
    return dry_run_result(ctx, result, u)


def cmd_start(ctx: Ctx, a: argparse.Namespace) -> dict:
    raw = vars(a)
    if a.role not in ROLES or (a.role in ctx.fw.roles and not ctx.fw.is_none):
        from ..framework.roles import compile_role
        spec = compile_role(ctx, a.role, None, {**raw, "_unique_name": not a.name})
        if a.name:
            spec.name = a.name
    else:
        spec = UnitSpec(name=a.name or a.role, role=a.role, kind="session", runtime=a.runtime,
                        host=getattr(a, "host", None), cwd=a.cwd, cwd_strategy="worktree" if a.worktree else "caller",
                        worktree={"base": a.base, "branch": a.branch} if a.worktree else None,
                        prompt=a.prompt, prompt_file=a.prompt_file, tier=a.tier, model=a.model, provider=getattr(a, "provider", None),
                        effort=a.effort, ctx_limit=a.ctx_limit, weight=a.weight, permission=a.permissions,
                        tags=_pairs(a.tag), settings=_pairs(a.set),
                        add_caps=[v.lstrip("+") for v in (a.cap or "").split(",") if v],
                        parent=ctx.caller.unit)
    spec.host = getattr(a, "host", None) or ctx.host_id
    if not a.name and not spec.framework_role:
        base = spec.name
        def next_counter(d):
            n = (d or {}).get(base, 0) + 1
            def candidate():
                return f"{base[:34]}-{n}"
            while state.get(candidate()) or tmux.managed(ctx.cfg).has_session(candidate()):
                n += 1
            return {**(d or {}), base: n}
        if ctx.dry_run:
            n = next_counter(store.read_json(paths.start_counter(), {}))[base]
        else:
            n = store.update_json(paths.start_counter(), next_counter, default={})[base]
        spec.name = f"{base[:34]}-{n}"
    if getattr(a, "idle", False):
        spec.prompt = None
        spec.prompt_file = None
        # An interactive prompt needs no repository or worktree before its first task.
        # Worktree creation remains an explicit choice for idle starts.
        spec.cwd_strategy = "worktree" if a.worktree else "caller"
        spec.worktree = {**(spec.worktree or {}), "start_idle": True}
        if a.worktree:
            for key in ("base", "branch"):
                if getattr(a, key, None):
                    spec.worktree[key] = getattr(a, key)
    return _start_result(ctx, start(ctx, spec, resume=a.resume,
                                     allow_shared_worktree=getattr(a, "allow_shared_worktree", False)))


def cmd_stop(ctx: Ctx, a: argparse.Namespace) -> dict:
    return stop(ctx, a.target)


def cmd_restart(ctx: Ctx, a: argparse.Namespace) -> dict:
    return restart(ctx, a.target, message=a.message, fresh=a.fresh)


def cmd_close(ctx: Ctx, a: argparse.Namespace) -> dict:
    return close(ctx, a.target)


def cmd_rename(ctx: Ctx, a: argparse.Namespace) -> dict:
    from .status import unit_json
    u = rename(ctx, a.target, a.new)
    if ctx.dry_run:
        from ..model import Activity, Observation
        act, obs = Activity(), Observation()
    else:
        _, _, act, obs = _snapshot(u.name)
    return {"unit": unit_json(u, act, obs), "renamed_from": a.target}


def cmd_auto(ctx: Ctx, a: argparse.Namespace) -> dict:
    return set_auto(ctx, a.target, a.state == "on")


def cmd_show(ctx: Ctx, a: argparse.Namespace) -> dict:
    return show(ctx, a.target)


def cmd_peek(ctx: Ctx, a: argparse.Namespace) -> dict:
    return peek(ctx, a.target, a.lines, a.escapes)


def cmd_wait(ctx: Ctx, a: argparse.Namespace) -> dict:
    return wait_until(ctx, a.target, a.until, util.parse_duration(a.timeout))


def cmd_attach(ctx: Ctx, a: argparse.Namespace) -> dict:
    from .activity import Poll
    if getattr(a, "shell", False):
        if a.nest or ":%" in a.target or a.target.startswith("%"):
            raise errors.usage("--shell requires a managed unit and cannot use --nest", "invalid_value")
        u = find(a.target)
        cwd = u.dir
        if not cwd or not Path(cwd).is_absolute() or not Path(cwd).is_dir():
            raise errors.usage("unit working directory is unavailable", "invalid_value",
                               hint="Restore the unit working directory, then open the shell again.")
        if not ctx.dry_run and not sys.stdin.isatty():
            raise errors.usage("attach needs a terminal", "no_tty")
        argv = [platform.login_shell(), "-l"]
        env = dict(os.environ)
        for key in ("TMUX", "TMUX_PANE", "AIRSHIP_UNIT", "AIRSHIP_CALLER", "AIRSHIP_FORWARDED", "AIRSHIP_JSON"):
            env.pop(key, None)
        if ctx.dry_run:
            return {"argv": argv, "env": {key: None for key in (
                "TMUX", "TMUX_PANE", "AIRSHIP_UNIT", "AIRSHIP_CALLER", "AIRSHIP_FORWARDED", "AIRSHIP_JSON")}, "cwd": cwd}
        try:
            os.chdir(cwd)
        except OSError as exc:
            raise errors.usage("cannot enter unit working directory", "invalid_value",
                               hint="Check the directory permissions, then open the shell again.") from exc
        os.execvpe(argv[0], argv, env)
        return {}
    if ":%" in a.target or a.target.startswith("%"):
        row = _pane_ref(a.target, Poll.take())
        srv = tmux.Server(path=row.socket) if row.server == "airship" else tmux.ForeignServer(row.server, row.socket)
        target = row.pane_id
    else:
        u = find(a.target)
        srv, target = _server(u), u.pane_id or u.target
    if not ctx.dry_run and not sys.stdin.isatty():
        raise errors.usage("attach needs a terminal", "no_tty")
    argv = srv.attach_argv(target, nest=a.nest)
    env = dict(os.environ)
    if a.nest:
        env.pop("TMUX", None)
    if ctx.dry_run:
        return {"argv": argv, "env": {"TMUX": env.get("TMUX")}}
    os.execvpe(argv[0], argv, env)
    return {}


def cmd_lane_run(ctx: Ctx, a: argparse.Namespace) -> dict:
    argv = list(a.argv)
    if argv[:1] == ["--"]:
        argv = argv[1:]
    spec = UnitSpec(name=a.name, role="lane", kind="command", argv=argv,
                    host=getattr(a, "host", None), cwd=a.cwd, cwd_strategy="worktree" if a.worktree else "caller",
                    worktree={"base": a.base} if a.worktree else None,
                    tags=_pairs(a.tag), weight=a.weight, parent=ctx.caller.unit, on_move="restart")
    return _start_result(ctx, start(ctx, spec))


def cmd_set(ctx: Ctx, a: argparse.Namespace) -> dict:
    if ctx.dry_run:
        u = _lookup(ctx, a.target)
        refuse_if_moving(u)
        if u.in_place:
            raise errors.refused("adopted in place: reparent to change settings", "not_adoptable")
        pending = {k: v for k in ("model", "effort", "ctx_limit", "provider") if (v := getattr(a, k, None)) is not None}
        if not pending:
            raise errors.usage("provide a model, effort or context limit")
        resolved = models.resolve(ctx, u.role, u.runtime, {"state": state.get(u.name) or u.to_json(), **pending})
        return {"unit": u.id, "pending": {**{k: resolved[k] for k in pending}, "apply": a.apply}, "apply": a.apply}
    from . import delivery
    with store.locked(paths.state_dir() / "placement.lock"), store.locked(store.lock_path(paths.unit_state(a.target))):
        u = find(a.target)
        refuse_if_moving(u)
        if u.in_place:
            raise errors.refused("adopted in place: reparent to change settings", "not_adoptable")
        if not u.runtime:
            raise errors.usage("command units have no model settings")
        flags = {k: v for k in ("model", "effort", "ctx_limit", "provider") if (v := getattr(a, k, None)) is not None}
        if not flags:
            raise errors.usage("provide a model, effort or context limit")
        recorded = models._refresh_context(ctx, u.name)
        resolved = models.resolve(ctx, u.role, u.runtime, {"state": recorded, **flags})
        pending = {k: resolved[k] for k in flags} | {"apply": a.apply}
        if "ctx_limit" in flags and runtimes.get(u.runtime).caps.refresh_mode == "handoff":
            state.update(u.name, ctx_limit=resolved["ctx_limit"], ctx_window=resolved["ctx_window"], window_source=resolved["window_source"],
                         ctx_limit_source=resolved.get("sources", {}).get("ctx_limit"))
            store.update_json(paths.unit_dir(u.name) / "spec.json", lambda spec: spec.update(
                ctx_limit=resolved["ctx_limit"], ctx_limit_source=resolved.get("sources", {}).get("ctx_limit")))
            pending.pop("ctx_limit", None)
            if set(pending) == {"apply"}:
                return {"unit": u.id, "pending": None, "apply": "now"}
        state.update(u.name, pending=pending)
        if a.apply == "now":
            restart(ctx, u.name)
        elif a.apply == "idle":
            _, pv, _, _ = _snapshot(u.name)
            if pv and not delivery.ready(u, pv):
                restart(ctx, u.name)
        return {"unit": u.id, "pending": (state.get(u.name) or {}).get("pending"), "apply": a.apply}


def cmd__finish(ctx: Ctx, a: argparse.Namespace) -> dict:
    name = getattr(a, "unit", None) or a.target
    if ctx.dry_run:
        return {"unit": name, "finished": True}
    with store.locked(store.lock_path(paths.unit_state(name))):
        if state.get(name) is None:
            return {"unit": name, "finished": True}
        state.update(name, state="stopped", exited_seen=util.now())
        return {"unit": name, "finished": True}
