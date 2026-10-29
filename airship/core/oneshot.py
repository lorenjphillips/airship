"""Headless, keyed runtime steps for re-entrant framework runners."""

from __future__ import annotations


import contextlib
import os
import re
import subprocess
import threading
import uuid
from typing import TYPE_CHECKING

from .. import secrets, errors, paths, store, util, runtimes
from ..model import LaunchSpec
from ..runtimes.base import Unsupported
from . import units, state, models, permissions, policy

if TYPE_CHECKING:
    import argparse
    from ..context import Ctx


def run(ctx, opts: dict) -> dict:
    name = ctx.caller.unit
    if not name:
        raise errors.refused("exec must run inside a runner unit", "exec_outside_runner")
    u = units.find(name)
    if u.kind != "runner":
        raise errors.refused("exec must run inside a runner unit", "exec_outside_runner")
    from ..moves.api import _exec_hold
    if not ctx.dry_run and _exec_hold(name):
        raise errors.not_ready("destination move was aborted", "move_cancelled")
    units.refuse_if_moving(units.find(name))
    ud = paths.unit_dir(name)
    spec = store.read_json(ud / "spec.json", {})
    allow = spec.get("allow") or {}
    access = opts.get("access") or allow.get("access", "write")
    if access not in ("read", "write"):
        raise errors.usage("invalid access", "invalid_value")
    if access == "write" and allow.get("access") == "read":
        raise errors.refused("exec cannot widen the role's access", "permissions_exceed_host")
    key = opts.get("key") or "step-" + uuid.uuid4().hex[:12]
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,79}", key):
        raise errors.usage("invalid exec key", "invalid_name")
    file = ud / "exec.json"
    if ctx.dry_run:
        return {"key": key, "runtime": opts.get("runtime") or u.runtime, "session_id": None,
                "started": None, "finished": None, "exit": None, "last_message": "", "denied": [], "dry_run": True}
    with store.locked(ud / ("exec." + key + ".lock")):
        previous = (store.read_json(file, {}) or {}).get(key, {})
        if previous.get("finished") is not None and not opts.get("again"):
            if opts.get("last_message"):
                store.write_text(opts["last_message"], previous.get("last_message", ""))
            return previous
        runtime = opts.get("runtime") or previous.get("runtime") or spec.get("runtime") or u.runtime
        adapter = runtimes.get(runtime)
        if not adapter.caps.exec_mode:
            raise errors.refused("runtime does not support headless steps", "requirement_missing")
        prompt = opts.get("prompt")
        if prompt is None and opts.get("prompt_file"):
            prompt = units._read_prompt(opts["prompt_file"])
        if prompt is None:
            raise errors.usage("provide a prompt or prompt file")
        policy.forbid_forgery(prompt)
        sid = None if opts.get("again") else previous.get("session_id")
        if sid:
            prompt = (state.get(name) or {}).get("move_resume_text") or "Continue from your last completed step."
        flags = {"model": spec.get("model"), "provider": spec.get("provider"), "effort": spec.get("effort"), "ctx_limit": spec.get("ctx_limit"),
                 **{k: v for k in ("model", "effort", "provider") if (v := opts.get(k)) is not None}}
        resolved = models.resolve(ctx, u.role, runtime, flags)
        provider = None
        if resolved.get("provider") != u.provider:
            raise errors.refused("runner steps must use the unit provider", "provider_unavailable",
                                 hint="restart the unit with the requested provider")
        if resolved.get("provider"):
            from . import providers
            provider = providers.require(ctx, runtime, resolved["provider"], resolved["model"])
        mode = permissions.effective_mode(ctx.host, spec.get("permission"))
        brief = (ud / "brief.md").read_text() if (ud / "brief.md").exists() else ""
        env = {"AIRSHIP_HOME": str(paths.home()), "AIRSHIP_UNIT": name, "AIRSHIP_HOST": ctx.host_id,
               "AIRSHIP_ACCESS": access, "AIRSHIP_SPEC": str(ud / "spec.json"),
               "AIRSHIP_FORWARDED": "0", "AIRSHIP_CALLER": ""}
        ls = LaunchSpec(unit=name, role=u.role, cwd=u.dir, unit_dir=str(ud), mode="exec",
                        model=resolved.get("model"), provider=provider, effort=resolved.get("effort"), ctx_limit=resolved.get("ctx_limit"),
                        permission=mode, allow=list(allow.get("bash", [])), extra_dirs=list(allow.get("write_dirs", [])),
                        brief=brief, prompt=prompt, resume_id=sid,
                        session_id=sid or (str(uuid.uuid4()) if adapter.caps.session_id_at_launch else None), env=env)
        try:
            plan = adapter.resume(ls) if sid else adapter.launch(ls)
        except Unsupported as e:
            ls.permission = "ask"
            ctx.warn("permissions_degraded", str(e))
            plan = adapter.resume(ls) if sid else adapter.launch(ls)
        units._plan_files(ud, plan)
        record = {"runtime": runtime, "session_id": plan.session_id or sid, "started": util.now(),
                  "finished": None, "exit": None, "last_message": "", "denied": [], "key": key}
        def save():
            store.update_json(file, lambda rows: {**(rows or {}), key: dict(record)})
        save()
        with contextlib.ExitStack() as stack:
            stdin = stack.enter_context(open(plan.stdin, "rb")) if plan.stdin else subprocess.DEVNULL
            log = stack.enter_context(open(ud / "exec.jsonl", "a", encoding="utf-8"))
            err = stack.enter_context(open(ud / "logs" / (key + ".log"), "a", encoding="utf-8"))
            try:
                with store.locked(store.lock_path(paths.unit_state(name))):
                    current = state.get(name) or {}
                    if not current:
                        raise errors.not_found(f"no unit {name}", "unit_not_found")
                    units.refuse_if_moving(u)
                    if (current.get("started"), current.get("pane_pid")) != (u.started, u.pane_pid):
                        raise errors.not_ready("runner changed before exec", "busy")
                    if provider:
                        env["AIRSHIP_LAUNCH_ID"] = current["launch_id"]
                        record["provider_launch"] = {"argv": list(plan.argv), "provider": provider["id"],
                                                     "runtime": runtime, "launch_id": current["launch_id"]}
                        save()
                    argv = paths.self_argv() + ["_provider-exec", provider["id"], "--key", key, "--", *plan.argv] if provider else plan.argv
                    proc = subprocess.Popen(argv, cwd=u.dir, env={**os.environ, **env, **plan.env},
                                            stdin=stdin, stdout=subprocess.PIPE, stderr=subprocess.PIPE if provider else err, text=True,
                                            start_new_session=True)
            except OSError as e:
                raise errors.internal(f"cannot launch headless runtime: {e}") from e
            error_thread = None
            if provider:
                def drain_errors():
                    for line in proc.stderr:
                        err.write(secrets.redact_line(line))
                        err.flush()
                error_thread = threading.Thread(target=drain_errors, daemon=True)
                error_thread.start()
            try:
                for line in proc.stdout:
                    line = secrets.redact_line(line)
                    log.write(line)
                    log.flush()
                    event = adapter.parse_exec_line(line)
                    if event:
                        if event.session_id:
                            record["session_id"] = event.session_id
                        if event.kind == "denied":
                            record["denied"].append(event.text)
                        if event.kind == "message":
                            record["last_message"] = event.text
                        save()
                record["exit"] = proc.wait()
            except BaseException:
                from ..host.procs import kill_pids, proc_tree, proc_table
                kill_pids([p["pid"] for p in reversed(proc_tree(proc.pid, proc_table()))])
                save()
                raise
            finally:
                proc.stdout.close()
                if error_thread:
                    error_thread.join(timeout=5)
                    proc.stderr.close()
        record["finished"] = util.now()
        save()
        if opts.get("last_message"):
            store.write_text(opts["last_message"], record["last_message"])
        return record


def cmd_exec(ctx: Ctx, a: argparse.Namespace) -> dict:
    result = run(ctx, vars(a))
    if result.get("exit"):
        raise errors.AirshipError("internal", f"headless runtime exited ({result['exit']})", data=result)
    return result
