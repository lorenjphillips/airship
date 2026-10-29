"""Compile framework data into policy-free launch requests."""
from __future__ import annotations

import json
import re
from pathlib import Path
from typing import TYPE_CHECKING
from .. import errors, inventory, paths, store, util
from ..model import ROLE_PRESETS, UnitSpec
from . import exec as hook_exec, loader, render, tiers
if TYPE_CHECKING:
    import argparse
    from ..context import Ctx


def _flags(role, flags):
    result = {f.name: f.default for f in role.flags}
    definitions = {f.name: f for f in role.flags}
    argv = list(flags.get("extra", []))
    i = 0
    while i < len(argv):
        token = argv[i]
        key, eq, value = token.removeprefix("--").partition("=")
        if not token.startswith("--") or key not in definitions:
            raise errors.usage(f"unknown flag for {role.name}: {token}", "bad_args")
        definition = definitions[key]
        if definition.type == "bool":
            if eq and value not in ("true", "false"):
                raise errors.usage(f"--{key} needs true or false", "invalid_value")
            result[key] = value != "false" if eq else True
        else:
            if not eq:
                i += 1
                if i >= len(argv):
                    raise errors.usage(f"--{key} needs a value", "bad_args")
                value = argv[i]
            try:
                result[key] = int(value) if definition.type == "int" else value.split(",") if definition.type == "list" else value
            except ValueError:
                raise errors.usage(f"--{key} needs an integer", "invalid_value") from None
        i += 1
    for key in definitions:
        if key in flags:
            result[key] = flags[key]
    return result


def _render_values(value, context):
    if isinstance(value, str):
        return render.render(value, context)
    if isinstance(value, dict):
        return {k: _render_values(v, context) for k, v in value.items()}
    if isinstance(value, list):
        return [_render_values(v, context) for v in value]
    return value


def _sample_context(fw, unit=None):
    """Also used by validation; all documented template variables are present."""
    from ..model import HostConfig
    host = HostConfig(id="host-a", label="Sample host").to_json()
    return {"operator": "operator", "core": {"version": "1.0.0"},
            "unit": {"name": "sample", "role": "orchestrator", "kind": "orchestrator", "runtime": "claude",
                     "dir": "/tmp", "unit_dir": "/tmp/unit", "handoff_path": "/tmp/unit/handoff.md",
                     "caps": {"refresh": True, "inbox": True, "restart": True}, "parent": None, **(unit or {})},
            "host": {**host, "label": "Sample host"}, "hosts": [host],
            "repo": {"name": "app", "remote": "github.com/you/app", "default_branch": "main"},
            "roles": loader.describe(fw, {})["roles"], "tiers": loader.describe(fw, {})["tiers"],
            "settings": fw.setting_values, "runtime": {"claude": True, "codex": False},
            "permission": {"mode": "ask", "ask": True, "auto": False, "unattended": False},
            "decisions": {"max_open": 3}, "ctx_limit": 1000, "ref": "42", "slug": "42", "vars": {},
            "goal": "Complete the task", "k": 1, "lim": 1000, "parent": None, "n": 1}


def compile_role(ctx, role: str, ref: str | None, flags: dict) -> UnitSpec:
    fw = ctx.fw
    if fw.broken:
        raise errors.AirshipError("framework", "configured framework is broken", code=fw.broken)
    definition = fw.roles.get(role)
    if definition is None:
        raise errors.not_found(f"role not found: {role}", "role_not_found",
                               hint="airship role ls; or use airship lane run")
    # ASSUMED(Role-only previews use an empty ref and skip executable resolvers.)
    preview = flags.get("_preview", False)
    if not preview and definition.ref.type != "none" and not ref:
        raise errors.usage(f"{role} needs {definition.ref.help or 'a reference'}", "bad_args")
    if definition.ref.type == "none" and ref:
        raise errors.usage(f"{role} does not take a reference", "bad_args")
    if definition.ref.pattern and ref and not re.fullmatch(definition.ref.pattern, ref):
        raise errors.usage(f"invalid {role} reference: {ref}", "invalid_ref")
    role_flags = _flags(definition, flags)
    settings = dict(fw.setting_values)
    for entry in flags.get("set", []) or []:
        key, sep, value = entry.partition("=")
        if not sep or key not in fw.settings:
            raise errors.usage(f"invalid setting: {entry}", "invalid_value")
        try:
            value = json.loads(value)
        except ValueError:
            pass
        settings[key] = loader._setting_value(fw.settings[key], value)
    caller = ctx.caller
    # ASSUMED(Launch ancestry belongs to the caller; resolver hooks cannot override it.)
    parent = caller.unit
    cwd = flags.get("cwd") or str(Path.cwd())
    context = _sample_context(fw)
    context.update(ref=ref or "", slug=util.safe_name(ref or role, fallback=role)[:24], parent=parent, vars=definition.vars,
                   settings=settings, goal=flags.get("prompt") or "")
    from ..repo import identity as repo_identity
    repo = repo_identity.identity(cwd)
    context["repo"] = {**repo, "remote": repo.get("remotes", {}).get(repo.get("upstream_remote")) or repo.get("url"),
                       "default_branch": repo.get("default_branch") or "HEAD"}
    mode = flags.get("permissions") or ctx.host.mode
    context["permission"] = {"mode": mode, **{k: mode == k for k in ("ask", "auto", "unattended")}}
    context["unit"].update(role=definition.kind, kind=definition.kind,
                           caps=ROLE_PRESETS[definition.kind].to_json())
    context["host"] = {**ctx.host.to_json(), "label": ctx.host.display}
    context["hosts"] = [host.to_json() for host in inventory.hosts(ctx.cfg)]
    resolved = {}
    if definition.resolve and not preview:
        resolved = hook_exec.call(fw, definition.resolve, "role.resolve", {
            "role": role, "ref": ref, "flags": role_flags,
            "caller": {"unit": caller.unit, "kind": caller.kind, "role": caller.role,
                       "cwd": cwd, "repo": context["repo"]}, "$settings": settings,
            "$dry_run": ctx.dry_run}, timeout=30)
        if resolved.get("refuse"):
            refusal = resolved["refuse"]
            raise errors.refused(refusal.get("message", "role refused"), "role_refused",
                                 hint=refusal.get("hint"), details={"framework_code": refusal.get("code")})
    context["vars"] = {**definition.vars, **resolved.get("vars", {})}
    if preview:
        # ASSUMED(Unresolved role vars render empty in previews, including conditional tests.)
        templates = [json.dumps(definition.cwd), json.dumps(definition.permissions)]
        templates += [Path(p).read_text() for p in
                      [definition.prompt, definition.kickoff, *(s.file for s in fw.brief)] if p]
        for template in templates:
            for key in re.findall(r"\bvars\.([A-Za-z0-9_.-]+)", template):
                if render._lookup_in(context["vars"], key.split(".")) is render._MISSING:
                    context["vars"][key] = ""
    name = flags.get("name") or resolved.get("name")
    if not name:
        counter = paths.state_dir() / "framework" / fw.name / f"counter-{role}.json"
        if "{{n}}" in (definition.name_template or ""):
            if ctx.dry_run:
                context["n"] = store.read_json(counter, {}).get("n", 0) + 1
            else:
                record = store.update_json(counter, lambda d: {"n": (d or {}).get("n", 0) + 1}, default={})
                context["n"] = record["n"]
        name = render.render(definition.name_template or "{{slug}}", context)
    if flags.get("_unique_name"):
        base = name
        def next_name(d):
            n = (d or {}).get(base, 0) + 1
            # Framework templates without a sequence still support repeated unnamed starts.
            while paths.unit_state(base if n == 1 else f"{base[:34]}-{n}").exists():
                n += 1
            return {**(d or {}), base: n}
        if ctx.dry_run:
            n = next_name(store.read_json(paths.start_counter(), {}))[base]
        else:
            n = store.update_json(paths.start_counter(), next_name, default={})[base]
        name = base if n == 1 else f"{base[:34]}-{n}"
    paths.unit_dir(name)  # validates before any file writes
    context["unit"].update(name=name, unit_dir=str(paths.unit_dir(name)), handoff_path=str(paths.unit_dir(name) / "handoff.md"), parent=parent)
    raw = loader._raw(ctx.cfg)
    runtime = flags.get("runtime") or definition.runtime or raw.get("defaults", {}).get(definition.kind + "_runtime")
    if runtime == "none":
        runtime = None
    elif runtime is None:
        runtime = raw.get("runtimes", {}).get(definition.kind)  # core selects its default when absent
    context["unit"]["runtime"] = runtime
    context["runtime"] = {"claude": runtime == "claude", "codex": runtime == "codex"}
    tier = flags.get("tier") or resolved.get("tier") or definition.tier or (fw.tiers.default if definition.runtime != "none" else None)
    if tier and tier not in fw.tiers.levels:
        tiers.effort_for(fw, tier, runtime or "*")
    worktree = _render_values({**definition.cwd, **resolved.get("cwd", {})}, context)
    strategy = worktree.pop("strategy", "caller")
    allow = _render_values(definition.permissions.get("allow", {}), context)
    allow["bash"] = allow.get("bash", []) + settings.get("tests.allow", [])
    prompt = Path(definition.prompt).read_text() if definition.prompt else ""
    prompt = render.render(prompt, context)
    if flags.get("prompt"):
        prompt += "\n\n" + flags["prompt"]
    brief = []
    for section in fw.brief:
        if definition.kind not in section.for_ and role not in section.for_:
            continue
        if section.when and not render.render("{{#if " + section.when + "}}yes{{/if}}", context):
            continue
        brief.append(render.render(Path(section.file).read_text(), context))
    if definition.kickoff:
        prompt = render.render(Path(definition.kickoff).read_text(), context)
    spec = UnitSpec(name=name, role=definition.kind, kind="runner" if definition.run else "session",
                    caps=ROLE_PRESETS[definition.kind], runtime=runtime, host=flags.get("host") or "auto", cwd=cwd,
                    cwd_strategy=strategy, worktree=worktree if strategy == "worktree" else None,
                    prompt=prompt, tier=tier, model=flags.get("model") or definition.model,
                    provider=flags.get("provider") or definition.provider, effort=flags.get("effort"),
                    weight=flags.get("weight") or resolved.get("weight") or definition.weight,
                    permission=flags.get("permissions"), parent=parent,
                    tags={**resolved.get("tags", {}), "role": role, "ref": ref or ""}, settings=settings,
                    run=definition.run, framework=fw.identity, framework_role=role,
                    on_move=definition.on_move or ("restart" if definition.run else "resume"),
                    brief="\n\n".join(brief), allow=allow)
    branch = context["vars"].get("branch") or worktree.get("branch")
    if branch:
        spec.tags["branch"] = branch
    if parent:
        spec.tags.setdefault("owner", parent)
    # The frozen UnitSpec has no separate runner vars/flags/placement-needs fields; preserve them
    # in its worktree metadata for the launch service to carry into spec.json.
    metadata = {"ref": ref, "flags": role_flags, "vars": context["vars"], "needs": resolved.get("needs", definition.needs),
                "affinity": resolved.get("affinity", {}), "requires_unattended": definition.requires_unattended, "repo": context["repo"], "mode": mode,
                "runtime_none": definition.runtime == "none", "framework_dir": definition.provenance.base_dir,
                "requires": fw.requires}
    spec.worktree = {**(spec.worktree or {}), **metadata}
    if definition.run and definition.prompt:
        spec.prompt_file = str(paths.unit_dir(name) / "prompts" / (role + ".md"))
        if not ctx.dry_run:
            store.write_text(spec.prompt_file, prompt)
    return spec


def cmd_lane(ctx: Ctx, a: argparse.Namespace) -> dict:
    if a.role in ctx.fw.roles and ctx.fw.roles[a.role].kind != "lane":
        raise errors.usage(f"{a.role} is an orchestrator role; use airship start", "bad_args")
    definition = ctx.fw.roles.get(a.role)
    if definition and definition.ref.type == "none" and a.ref and a.extra:
        a.extra.append(a.ref)
        a.ref = None
    spec = compile_role(ctx, a.role, a.ref, vars(a))
    return {**ctx._start_unit(spec), "role": a.role, "ref": a.ref}


def cmd_role_ls(ctx: Ctx, a: argparse.Namespace) -> dict:
    return {"roles": loader.describe(ctx.fw, ctx.cfg)["roles"]}
