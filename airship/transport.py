"""In-process dispatch and noninteractive SSH transport through the controller."""
from __future__ import annotations

import concurrent.futures
import contextvars
import io
import json
import os
import queue
import shlex
import signal
import subprocess
import tempfile
import threading
import time
from pathlib import Path
from typing import Any, Callable

from . import SCHEMA, errors, inventory, paths, store
from .model import Envelope

RESULTS = ("ok", "refused", "failed", "unknown")
REMOTE_BIN = ".airship/bin/airship"
LocalDispatch = Callable[[list[str], dict], Envelope]
_local_dispatch: LocalDispatch | None = None
_caller = contextvars.ContextVar("airship_caller", default=None)




def set_local_dispatch(fn: LocalDispatch | None) -> None:
    global _local_dispatch
    _local_dispatch = fn


def local_dispatch() -> LocalDispatch | None:
    return _local_dispatch


def _failure(host, argv, exc):
    return Envelope(command=" ".join(argv[:2]), host=host, ok=False,
                    error=errors.unreachable(str(exc)).to_json())


def _control_path():
    root = paths.run_dir()
    # %C expands to a 40-byte connection hash.
    if len(os.fsencode(root / ("cm-" + "x" * 40))) > 100:
        root = Path(tempfile.gettempdir()) / f"airship-{os.getuid()}"
        if len(os.fsencode(root / ("cm-" + "x" * 40))) > 100:
            root = Path("/tmp") / f"airship-{os.getuid()}"
        root.mkdir(mode=0o700, parents=True, exist_ok=True)
        if root.is_symlink() or root.stat().st_uid != os.getuid():
            raise errors.unreachable("unsafe SSH control directory")
        os.chmod(root, 0o700)
        def record(data):
            entry = {"kind": "ssh_control", "path": str(root)}
            if entry not in data.setdefault("outside", []):
                data["outside"].append(entry)
        store.update_json(paths.install_file(), record, default={"version": 1, "outside": []})
    else:
        root.mkdir(mode=0o700, parents=True, exist_ok=True)
    return str(root / "cm-%C")


def ssh_argv(cfg, host: str, argv: list[str], *, tty: bool = False) -> list[str]:
    target = inventory.get(cfg, host)
    if not target.ssh or target.ssh.startswith("-") or any(c.isspace() or ord(c) < 32 for c in target.ssh):
        raise errors.unreachable(f"host {target.id} has no valid SSH alias")
    prefix = ["AIRSHIP_FORWARDED=1"]
    for key in ("AIRSHIP_CALLER", "AIRSHIP_CLIENT"):
        value = (_caller.get() if key == "AIRSHIP_CALLER" else None) or os.environ.get(key, "cli" if key == "AIRSHIP_CLIENT" else "")
        if value:
            prefix.append(f"{key}={shlex.quote(value)}")
    args = list(argv)
    cut = args.index("--") if "--" in args else len(args)
    if not tty and "--json" not in args[:cut]:
        args.insert(cut, "--json")
    command = " ".join(prefix + [shlex.quote(REMOTE_BIN), *map(shlex.quote, args)])
    if tty:
        # ASSUMED(missing infocmp uses the widely available xterm-256color fallback).
        command = ('if ! infocmp "$TERM" >/dev/null 2>&1; then TERM=xterm-256color; fi; '
                   'export TERM; ' + command)
    return ["ssh", "-t" if tty else "-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10",
            "-o", "ControlMaster=auto", "-o", f"ControlPath={_control_path()}",
            "-o", "ControlPersist=10m", target.ssh, command]


def _decode(host, argv, stdout, returncode, stderr=b""):
    if returncode == 255:
        return _failure(host, argv, stderr.decode(errors="replace") or "SSH connection lost")
    try:
        raw = json.loads(stdout)
        if (not isinstance(raw, dict) or type(raw.get("ok")) is not bool
                or not isinstance(raw.get("command"), str) or not isinstance(raw.get("host"), str)):
            raise ValueError("remote did not return an envelope")
        schema = raw.get("schema")
        if not isinstance(schema, str):
            raise ValueError("remote envelope needs a schema")
        if schema != SCHEMA:
            return Envelope(command=raw["command"], host=host, ok=False, error=errors.refused(
                f"{host} speaks {schema}, this host {SCHEMA}", "version_skew",
                hint=f"airship host deploy {host}").to_json())
        env = Envelope.from_json(raw)
        if not env.ok and (not isinstance(env.error, dict) or env.error.get("kind") not in errors.EXIT):
            raise ValueError("remote returned an invalid error")
        if returncode != env.exit_code:
            raise ValueError("remote exit status does not match its envelope")
        return env
    except (ValueError, TypeError) as exc:
        return _failure(host, argv, f"invalid remote response: {exc}; {stderr.decode(errors='replace')[:500]}")


def _local(cfg, host, argv, input=None, on_event=None, stdout=None):
    if _local_dispatch is None:
        return _failure(host, argv, "local dispatcher is not registered")
    overrides = {"cfg": cfg, "host_id": inventory.get(cfg, host).id}
    if input is not None:
        overrides["stdin"] = input if hasattr(input, "read") else io.BytesIO(input.encode() if isinstance(input, str) else input)
    if stdout is not None:
        overrides["stdout"] = stdout
    if on_event is not None:
        overrides["emit"] = on_event
    try:
        return _local_dispatch(list(argv), overrides)
    except errors.AirshipError as exc:
        return Envelope(command=" ".join(argv[:2]), host=host, ok=False, error=exc.to_json(), data=exc.data)


def call(cfg, host: str, argv: list[str], *, timeout: float | None = 60,
         input: str | bytes | None = None) -> Envelope:
    inventory.get(cfg, host)
    if inventory.is_local(cfg, host):
        return _local(cfg, host, argv, input)
    # ASSUMED(A plain doctor request is the terminal read-only hop for mesh peer checks.)
    # No flags or stdin: it cannot request mesh recursion, repair, canaries or routing.
    if os.environ.get("AIRSHIP_FORWARDED") == "1" and not (argv == ["doctor"] and input is None):
        return Envelope(command=" ".join(argv[:2]), host=host, ok=False,
                        error=errors.usage("a forwarded invocation cannot forward again", "bad_args").to_json())
    try:
        proc = subprocess.run(ssh_argv(cfg, host, argv), input=input.encode() if isinstance(input, str) else input or b"",
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=timeout)
        return _decode(host, argv, proc.stdout, proc.returncode, proc.stderr)
    except (OSError, subprocess.TimeoutExpired, errors.AirshipError) as exc:
        return _failure(host, argv, exc)


def _kill(proc):
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    proc.wait()


def stream(cfg, host: str, argv: list[str], *, on_event: Callable[[dict], None],
           timeout: float | None = None, input: str | bytes | queue.Queue | None = None,
           cancel: threading.Event | None = None) -> Envelope:
    inventory.get(cfg, host)
    if inventory.is_local(cfg, host):
        return _local(cfg, host, argv, input, on_event)
    if os.environ.get("AIRSHIP_FORWARDED") == "1":
        return _failure(host, argv, "a forwarded invocation cannot forward again")
    proc = None
    try:
        with tempfile.TemporaryFile() as err:
            proc = subprocess.Popen(ssh_argv(cfg, host, argv), stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=err, start_new_session=True)
            lines = queue.Queue()
            def read():
                try:
                    for line in proc.stdout:
                        lines.put(line)
                finally:
                    lines.put(None)
            def write():
                try:
                    if isinstance(input, queue.Queue):
                        while proc.poll() is None and not (cancel and cancel.is_set()):
                            try:
                                chunk = input.get(timeout=.05)
                            except queue.Empty:
                                continue
                            if chunk is None:
                                break
                            proc.stdin.write(chunk.encode() if isinstance(chunk, str) else chunk)
                            proc.stdin.flush()
                    else:
                        proc.stdin.write(input.encode() if isinstance(input, str) else input or b"")
                        proc.stdin.flush()
                except (BrokenPipeError, OSError):
                    pass
                finally:
                    proc.stdin.close()
            reader = threading.Thread(target=read, daemon=True)
            writer = threading.Thread(target=write, daemon=True)
            reader.start()
            writer.start()
            deadline = time.monotonic() + timeout if timeout is not None else None
            final = None
            while True:
                if cancel and cancel.is_set():
                    raise OSError("stream cancelled")
                if deadline is not None and time.monotonic() >= deadline:
                    raise subprocess.TimeoutExpired(proc.args, timeout)
                try:
                    line = lines.get(timeout=.05)
                except queue.Empty:
                    continue
                if line is None:
                    break
                obj = json.loads(line)
                if isinstance(obj, dict) and type(obj.get("ok")) is bool and final is None:
                    final = line
                elif isinstance(obj, dict) and final is None:
                    on_event(obj)
                else:
                    raise ValueError("invalid JSONL event order")
            code = proc.wait(timeout=max(0, deadline - time.monotonic()) if deadline else None)
            reader.join()
            writer.join()
            proc.stdout.close()
            err.seek(0)
            return _decode(host, argv, final or b"", code, err.read())
    except (OSError, ValueError, subprocess.TimeoutExpired, errors.AirshipError) as exc:
        if proc is not None:
            _kill(proc)
        return _failure(host, argv, exc)
    finally:
        if proc is not None:
            if proc.poll() is None:
                _kill(proc)
            for handle in (proc.stdin, proc.stdout):
                if handle is not None and not handle.closed:
                    handle.close()


def fanout(cfg, hosts: list[str], argv: list[str], *, timeout: float | None = 60) -> dict[str, Envelope]:
    excluded = {h.id for h in inventory.hosts(cfg)} - set(inventory._routable_ids(cfg))
    hosts = [host for host in hosts if host not in excluded]
    if not hosts:
        return {}
    caller = _caller.get()
    def one(host):
        token = _caller.set(caller)
        try:
            return call(cfg, host, argv, timeout=timeout)
        except Exception as exc:
            return _failure(host, argv, exc)
        finally:
            _caller.reset(token)
    with concurrent.futures.ThreadPoolExecutor(max_workers=min(32, len(hosts))) as pool:
        results = list(pool.map(one, hosts))
    return dict(zip(hosts, results))


def _process_argv(cfg, host, argv):
    if inventory.is_local(cfg, host):
        return [*paths.self_argv(), *argv]
    return ssh_argv(cfg, host, argv)


def _source_result(host, argv, code, stderr):
    if code == 0:
        return Envelope(command=" ".join(argv[:2]), host=host, data={})
    if code == 255 or code < 0:
        return _failure(host, argv, stderr.decode(errors="replace") or f"source exited {code}")
    kind = errors.KIND_BY_EXIT.get(code, "internal")
    specific = errors.DEFAULT_CODE.get(kind, errors.CODES[kind][0])
    exc = errors.AirshipError(kind, stderr.decode(errors="replace") or f"source exited {code}", code=specific)
    return Envelope(command=" ".join(argv[:2]), host=host, ok=False, error=exc.to_json())


def pipe(cfg, src: str, src_argv: list[str], dst: str, dst_argv: list[str], *,
         timeout: float | None = None) -> tuple[Envelope, Envelope]:
    inventory.get(cfg, src)
    inventory.get(cfg, dst)
    if _local_dispatch is not None and (inventory.is_local(cfg, src) or inventory.is_local(cfg, dst)):
        return _pipe_local(cfg, src, src_argv, dst, dst_argv, timeout)
    source = dest = None
    deadline = time.monotonic() + timeout if timeout is not None else None
    def remaining():
        return max(0, deadline - time.monotonic()) if deadline else None
    if os.environ.get("AIRSHIP_FORWARDED") == "1" and (not inventory.is_local(cfg, src) or not inventory.is_local(cfg, dst)):
        return (_failure(src, src_argv, "forwarding loop"), _failure(dst, dst_argv, "forwarding loop"))
    try:
        with tempfile.TemporaryFile() as srcerr, tempfile.TemporaryFile() as dsterr:
            source = subprocess.Popen(_process_argv(cfg, src, src_argv), stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=srcerr, start_new_session=True)
            dest = subprocess.Popen(_process_argv(cfg, dst, dst_argv), stdin=source.stdout, stdout=subprocess.PIPE, stderr=dsterr, start_new_session=True)
            source.stdout.close()
            output, _ = dest.communicate(timeout=remaining())
            code = source.wait(timeout=remaining())
            srcerr.seek(0)
            dsterr.seek(0)
            src_result = _source_result(src, src_argv, code, srcerr.read())
            return src_result, _decode(dst, dst_argv, output, dest.returncode, dsterr.read())
    except (OSError, subprocess.TimeoutExpired, errors.AirshipError) as exc:
        return _failure(src, src_argv, exc), _failure(dst, dst_argv, exc)
    finally:
        for proc in (source, dest):
            if proc is not None and proc.poll() is None:
                _kill(proc)
        for proc in (source, dest):
            if proc is not None and proc.stdout is not None:
                proc.stdout.close()


def _pipe_local(cfg, src, src_argv, dst, dst_argv, timeout):
    """Spool raw bytes through the controller; local endpoints stay in process."""
    proc = None
    deadline = time.monotonic() + timeout if timeout is not None else None
    def remaining():
        return max(0, deadline - time.monotonic()) if deadline else None
    if os.environ.get("AIRSHIP_FORWARDED") == "1" and (not inventory.is_local(cfg, src) or not inventory.is_local(cfg, dst)):
        return _failure(src, src_argv, "forwarding loop"), _failure(dst, dst_argv, "forwarding loop")
    try:
        with tempfile.TemporaryFile() as data, tempfile.TemporaryFile() as err:
            if inventory.is_local(cfg, src):
                source = _local(cfg, src, src_argv, stdout=data)
            else:
                proc = subprocess.Popen(ssh_argv(cfg, src, src_argv), stdin=subprocess.DEVNULL,
                                        stdout=data, stderr=err, start_new_session=True)
                code = proc.wait(timeout=remaining())
                err.seek(0)
                source = _source_result(src, src_argv, code, err.read())
            if not source.ok:
                return source, _failure(dst, dst_argv, "source transfer failed")
            data.seek(0)
            if inventory.is_local(cfg, dst):
                dest = _local(cfg, dst, dst_argv, input=data)
            else:
                err.seek(0)
                err.truncate()
                proc = subprocess.Popen(ssh_argv(cfg, dst, dst_argv), stdin=data,
                                        stdout=subprocess.PIPE, stderr=err, start_new_session=True)
                out, _ = proc.communicate(timeout=remaining())
                err.seek(0)
                dest = _decode(dst, dst_argv, out, proc.returncode, err.read())
            return source, dest
    except (OSError, subprocess.TimeoutExpired, errors.AirshipError) as exc:
        return _failure(src, src_argv, exc), _failure(dst, dst_argv, exc)
    finally:
        if proc is not None:
            if proc.poll() is None:
                _kill(proc)
            if proc.stdout is not None:
                proc.stdout.close()


def ping(cfg, host: str, *, timeout: float = 10) -> bool:
    return call(cfg, host, ["version"], timeout=timeout).ok


def classify(result: Any) -> str:
    if isinstance(result, dict):
        result = Envelope.from_json(result) if type(result.get("ok")) is bool else None
    if not isinstance(result, Envelope):
        return "unknown"
    if result.ok:
        return "ok"
    kind = (result.error or {}).get("kind")
    if kind == "unreachable":
        return "unknown"
    return "refused" if kind in ("usage", "refused", "not_found", "no_capacity", "ambiguous") else "failed"
