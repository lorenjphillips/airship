"""Call framework executables: JSON in, JSON out, failure policy (frameworks.md §6).

`call(fw, entry, hook, input, timeout=…)` runs one hook and returns its `result`.

- `hook` is the hook name (`tick.check`), optionally with the hook id after a colon
  (`tick.check:stall`). The id keys the persisted state blob and is sent as `id`.
- Keys of `input` starting with `$` are request fields, not hook input: `$id` (same as the colon
  form), `$dry_run`, `$host` (`{id, label}`), `$settings` (overrides `fw.setting_values`) and
  `$cwd` (the working directory; `move.rehydrate` passes the workspace root).
- Any crash, timeout, non-JSON or oversized output, or `ok:false` raises framework
  `framework_hook_failed` with `details{hook, entry, reason, exit, stderr_tail, error}`. Callers
  apply the per-hook policy of frameworks.md §6.5 (skip, cache, warn, refuse).
"""

from __future__ import annotations

import json
import os
import signal
import subprocess
import sys
from pathlib import Path
from typing import Any

from .. import VERSION, errors, paths, store, util
from .model import Framework


MAX_OUTPUT = 1 << 20
MAX_STATE = 64 * 1024
# Variables a hook must never inherit (frameworks.md §6.1; 00-architecture.md §10 rule 16).
_SCRUB_ENV = ("AIRSHIP_UNIT", "AIRSHIP_SPEC", "TMUX", "TMUX_PANE", "AIRSHIP_CALLER",
              "AIRSHIP_FORWARDED", "AIRSHIP_UNIT_DIR", "AIRSHIP_PARENT")


def _fail(hook: str, entry: str, reason: str, *, exit: int | None = None, stderr: str = "",
          error: dict | None = None) -> errors.AirshipError:
    tail = "\n".join(stderr.splitlines()[-20:])
    msg = f"framework hook {hook} failed: {reason}"
    hint = (error or {}).get("hint") or f"see {paths.log_file('framework.log')}"
    return errors.AirshipError("framework", msg, code="framework_hook_failed", hint=hint,
                               details={"hook": hook, "entry": entry, "reason": reason,
                                        "exit": exit, "stderr_tail": tail, "error": error})


def _framework_dir(entry: Path, fw: Framework) -> Path:
    """The declaring framework's directory: the nearest parent holding framework.json."""
    for parent in entry.parents:
        if (parent / "framework.json").is_file():
            return parent
    return Path(fw.path) if fw.path else entry.parent


def _airship_bin() -> str:
    """Absolute path of an `airship` executable for hooks and runners to call back into."""
    if os.environ.get("AIRSHIP_BIN"):
        return os.environ["AIRSHIP_BIN"]
    wrapper = paths.bin_wrapper()
    if wrapper.is_file():
        return str(wrapper)
    shim = paths.run_dir() / "airship"
    argv = " ".join(_sh_quote(a) for a in paths.self_argv())
    body = f'#!/bin/sh\nexec {argv} "$@"\n'
    try:
        if not shim.is_file() or shim.read_text() != body:
            store.write_text(shim, body, mode=0o700)
    except OSError:
        return str(wrapper)
    return str(shim)


def _sh_quote(s: str) -> str:
    return "'" + s.replace("'", "'\\''") + "'"


def _state_file(fw: Framework, hook: str, hook_id: str) -> Path:
    name = util.safe_name(fw.name, fallback="framework")
    return paths.state_dir() / "framework" / name / f"{hook}." \
                                                   f"{util.safe_name(hook_id or 'default')}.json"


def _argv(entry: Path, hook: str) -> list[str]:
    if entry.suffix == ".py":
        return [sys.executable, str(entry), hook]
    return [str(entry), hook]


def _env(fw: Framework, fw_dir: Path, hook: str, host_id: str, home=None) -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if k not in _SCRUB_ENV}
    if home:
        shim = Path(home) / "airship"
        store.write_text(shim, '#!/bin/sh\nexec ' + " ".join(_sh_quote(a) for a in paths.self_argv()) + ' "$@"\n', mode=0o700)
        binary = str(shim)
    else:
        binary = _airship_bin()
    env.update({
        "AIRSHIP_API": "1", "AIRSHIP_HOME": str(home or paths.home()), "AIRSHIP_BIN": binary,
        "AIRSHIP_HOST": host_id, "AIRSHIP_FRAMEWORK_DIR": str(fw_dir),
        "AIRSHIP_FRAMEWORK": fw.identity, "AIRSHIP_HOOK": hook,
    })
    package_root = paths.running_zipapp() or Path(__file__).resolve().parents[2]
    env["PYTHONPATH"] = str(package_root) + (os.pathsep + env["PYTHONPATH"] if env.get("PYTHONPATH") else "")
    return env


def _run(argv: list[str], request: bytes, *, cwd: str, env: dict, timeout: float) -> tuple[int | None, bytes, bytes, str]:
    """(exit, stdout, stderr, problem) with the process group killed on timeout."""
    try:
        p = subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                             stderr=subprocess.PIPE, cwd=cwd, env=env, start_new_session=True)
    except (FileNotFoundError, PermissionError, OSError) as e:
        return None, b"", b"", f"cannot run: {e.strerror or e}"
    try:
        out, err = p.communicate(request, timeout=timeout)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(p.pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            pass
        out, err = p.communicate()
        return p.returncode, out, err, f"timed out after {timeout:g}s"
    return p.returncode, out, err, ""


def _log(hook: str, entry: str, stderr: str, lines: list | None = None) -> None:
    text = stderr.strip()
    for line in lines or []:
        util.log(f"{hook} {Path(entry).name}: {util.one_line(line, 500)}", file="framework.log")
    if text:
        util.log(f"{hook} {Path(entry).name} stderr:\n{text}", file="framework.log")


def _call(fw: Framework, entry: str, hook: str, input: dict, *, timeout: float) -> dict:
    """Run one hook; `.py` runs with sys.executable; the process group is killed on timeout; stderr → framework.log."""
    hook_name, _, hook_id = hook.partition(":")
    payload = dict(input or {})
    hook_id = str(payload.pop("$id", hook_id) or "")
    dry_run = bool(payload.pop("$dry_run", False))
    home = payload.pop("$home", None)
    host = payload.pop("$host", None) or {"id": os.environ.get("AIRSHIP_HOST", ""), "label": ""}
    settings = payload.pop("$settings", None)
    cwd_override = payload.pop("$cwd", None)
    path = Path(entry)
    if not path.is_absolute():
        path = Path(fw.path or ".") / path
    fw_dir = _framework_dir(path, fw)
    if not path.is_file():
        raise _fail(hook_name, str(path), "executable not found")
    if path.suffix != ".py" and not os.access(path, os.X_OK):
        raise _fail(hook_name, str(path), "not executable (needs .py or the exec bit and a shebang)")
    state_path = _state_file(fw, hook_name, hook_id)
    state = {} if dry_run else store.read_json(state_path, {}) or {}
    request = {
        "api": 1, "hook": hook_name, "id": hook_id, "dry_run": dry_run, "now": util.now(),
        "core": {"version": VERSION},
        "framework": {"name": fw.name, "version": fw.version, "dir": str(fw_dir)},
        "host": host, "settings": dict(fw.setting_values if settings is None else settings),
        "state": state, "input": payload,
    }
    cwd = str(cwd_override or fw_dir)
    rc, out, err, problem = _run(_argv(path, hook_name), json.dumps(request).encode(), cwd=cwd,
                                 env=_env(fw, fw_dir, hook_name, str(host.get("id") or ""), home),
                                 timeout=timeout)
    stderr = err.decode(errors="replace")
    if problem:
        _log(hook_name, str(path), stderr)
        raise _fail(hook_name, str(path), problem, exit=rc, stderr=stderr)
    if len(out) > MAX_OUTPUT:
        _log(hook_name, str(path), stderr)
        raise _fail(hook_name, str(path), f"output over {MAX_OUTPUT} bytes", exit=rc, stderr=stderr)
    try:
        resp = json.loads(out.decode(errors="replace") or "null")
    except ValueError:
        resp = None
    _log(hook_name, str(path), stderr, resp.get("log") if isinstance(resp, dict) else None)
    if not isinstance(resp, dict):
        raise _fail(hook_name, str(path), "stdout is not one JSON object", exit=rc, stderr=stderr)
    if type(resp.get("api")) is not int or resp["api"] != 1:
        raise _fail(hook_name, str(path), "response API is not 1", exit=rc, stderr=stderr)
    if rc != 0 or resp.get("ok") is not True:
        error = resp.get("error") if isinstance(resp.get("error"), dict) else None
        reason = (error or {}).get("message") or (f"exit {rc}" if rc else "ok is not true")
        raise _fail(hook_name, str(path), reason, exit=rc, stderr=stderr, error=error)
    new_state = resp.get("state")
    if new_state is not None and not isinstance(new_state, dict):
        raise _fail(hook_name, str(path), "state must be an object", exit=rc, stderr=stderr)
    if isinstance(new_state, dict) and len(json.dumps(new_state).encode()) > MAX_STATE:
        raise _fail(hook_name, str(path), f"state over {MAX_STATE} bytes", exit=rc, stderr=stderr)
    result = resp.get("result", {})
    if not isinstance(result, dict):
        raise _fail(hook_name, str(path), "result must be an object", exit=rc, stderr=stderr)
    if isinstance(new_state, dict) and not dry_run and new_state != state:
        store.write_json(state_path, new_state)
    return result


def call(fw: Framework, entry: str, hook: str, input: dict, *, timeout: float) -> dict:
    """Serialize one hook's read/run/write state cycle and enforce its JSON contract."""
    name, _, id_ = hook.partition(":")
    if name not in ("describe", "role.resolve", "refresh.busy", "tick.check", "status.collect", "move.preflight", "move.rehydrate"):
        raise _fail(name, entry, "unknown hook")
    id_ = str((input or {}).get("$id", id_) or "")
    if (input or {}).get("$dry_run"):
        return _call(fw, entry, hook, input, timeout=timeout)
    with store.locked(store.lock_path(_state_file(fw, name, id_))):
        return _call(fw, entry, hook, input, timeout=timeout)
