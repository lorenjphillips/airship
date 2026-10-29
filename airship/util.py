"""Shared helpers: subprocess, clock, logging, parsing, digests and notification storage.

Time, sleep and subprocess go through this module so tests can swap them (`set_clock`,
`set_runner`; 00-architecture.md §10 rule 13).
"""

from __future__ import annotations

import datetime as _dt
import hashlib
import os
import re
import stat
import subprocess
import sys
import time
import traceback
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable, Mapping, Protocol, Sequence

from . import errors

# ---------------------------------------------------------------------------------------------
# Clock seam


class Clock(Protocol):
    def time(self) -> float: ...
    def monotonic(self) -> float: ...
    def sleep(self, seconds: float) -> None: ...


class SystemClock:
    def time(self) -> float:
        return time.time()

    def monotonic(self) -> float:
        return time.monotonic()

    def sleep(self, seconds: float) -> None:
        if seconds > 0:
            time.sleep(seconds)


_clock: Clock = SystemClock()


def set_clock(clock: Clock | None) -> Clock:
    """Install `clock` (None restores the system clock); returns the previous one."""
    global _clock
    prev = _clock
    _clock = clock if clock is not None else SystemClock()
    return prev


def now() -> int:
    """Unix seconds (int), from the installed clock."""
    return int(_clock.time())


def now_f() -> float:
    return _clock.time()


def monotonic() -> float:
    return _clock.monotonic()


def sleep(s: float) -> None:
    _clock.sleep(s)


# ---------------------------------------------------------------------------------------------
# Subprocess seam


@dataclass(slots=True)
class Proc:
    rc: int
    out: str
    err: str

    @property
    def ok(self) -> bool:
        return self.rc == 0


Runner = Callable[..., Proc]


def _system_run(argv: Sequence[str], *, timeout: float | None = 30, input: str | bytes | None = None,
                env: Mapping[str, str] | None = None, cwd: str | os.PathLike | None = None) -> Proc:
    binary = isinstance(input, bytes)
    try:
        cp = subprocess.run(
            list(argv), input=input, capture_output=True, timeout=timeout,
            env=dict(env) if env is not None else None, cwd=cwd,
            stdin=None if input is not None else subprocess.DEVNULL,
            text=not binary, start_new_session=False,
        )
    except FileNotFoundError as e:
        return Proc(127, "", f"{argv[0]}: not found ({e.strerror or e})")
    except PermissionError as e:
        return Proc(126, "", f"{argv[0]}: {e.strerror or e}")
    except subprocess.TimeoutExpired as e:
        out = e.stdout.decode(errors="replace") if isinstance(e.stdout, bytes) else (e.stdout or "")
        err = e.stderr.decode(errors="replace") if isinstance(e.stderr, bytes) else (e.stderr or "")
        return Proc(124, out, (err + f"\ntimed out after {timeout}s").strip())
    out, err = cp.stdout, cp.stderr
    if binary:
        out = out.decode(errors="replace")
        err = err.decode(errors="replace")
    return Proc(cp.returncode, out or "", err or "")


_runner: Runner = _system_run


def set_runner(runner: Runner | None) -> Runner:
    """Install a fake for `run()` (None restores subprocess); returns the previous one."""
    global _runner
    prev = _runner
    _runner = runner if runner is not None else _system_run
    return prev


def run(argv: Sequence[str], *, timeout: float | None = 30, input: str | bytes | None = None,
        env: Mapping[str, str] | None = None, cwd: str | os.PathLike | None = None) -> Proc:
    """Run argv and capture output. Never raises for a failing or missing program: rc 127 =
    not found, 124 = timeout. stdin is /dev/null unless `input` is given (nothing prompts)."""
    return _runner(argv, timeout=timeout, input=input, env=env, cwd=cwd)


def run_to(argv: Sequence[str], path: str | os.PathLike, *, timeout: float | None = None,
           env: Mapping[str, str] | None = None, cwd: str | os.PathLike | None = None) -> int:
    """Run argv with stdout and stderr appended to `path`; returns the exit code."""
    Path(path).parent.mkdir(parents=True, exist_ok=True)
    with open(path, "ab") as fh:
        try:
            cp = subprocess.run(list(argv), stdin=subprocess.DEVNULL, stdout=fh, stderr=fh,
                                timeout=timeout, env=dict(env) if env is not None else None,
                                cwd=cwd)
        except FileNotFoundError:
            fh.write(f"{argv[0]}: not found\n".encode())
            return 127
        except subprocess.TimeoutExpired:
            fh.write(f"timed out after {timeout}s\n".encode())
            return 124
    return cp.returncode


_DETACH_LAUNCHER = r"""
import os, subprocess, sys, json
spec = json.loads(sys.argv[1])
log = open(spec["log"], "ab")
p = subprocess.Popen(spec["argv"], stdin=subprocess.DEVNULL, stdout=log, stderr=log,
                     cwd=spec["cwd"], env=spec["env"], start_new_session=True, close_fds=True)
sys.stdout.write(str(p.pid))
"""


def spawn_detached(argv: Sequence[str], log_path: str | os.PathLike, *,
                   env: Mapping[str, str] | None = None, cwd: str | os.PathLike | None = None) -> int:
    """Start argv fully detached (double fork via a short-lived launcher, new session, stdin
    /dev/null, output appended to `log_path`). Returns the helper's pid. The helper never
    writes to a pipe the caller holds."""
    import json

    from . import paths  # L0 sibling

    log_path = Path(log_path)
    log_path.parent.mkdir(parents=True, exist_ok=True)
    workdir = Path(cwd) if cwd is not None else paths.home()
    if not workdir.is_dir():
        workdir = Path("/")
    spec = {"argv": list(argv), "log": str(log_path), "cwd": str(workdir),
            "env": dict(env) if env is not None else dict(os.environ)}
    cp = subprocess.run([sys.executable, "-c", _DETACH_LAUNCHER, json.dumps(spec)],
                        stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30,
                        start_new_session=True)
    if cp.returncode != 0 or not cp.stdout.strip().isdigit():
        raise errors.internal(f"could not start detached helper: {one_line(cp.stderr) or cp.returncode}",
                              details={"argv": list(argv), "log": str(log_path)})
    return int(cp.stdout.strip())


def run_terminal_flow(argv, *, env, input_path, output, continuing, timeout=600):
    import codecs
    import pty
    import selectors
    import signal
    import termios

    master, slave = pty.openpty()
    process = None
    input_descriptor = None
    selector = selectors.DefaultSelector()
    decoder = codecs.getincrementaldecoder("utf-8")("replace")
    try:
        attributes = termios.tcgetattr(slave)
        attributes[3] &= ~(termios.ECHO | termios.ECHONL)
        termios.tcsetattr(slave, termios.TCSANOW, attributes)
        os.mkfifo(input_path, 0o600)
        input_descriptor = os.open(input_path, os.O_RDWR | os.O_NONBLOCK | os.O_NOFOLLOW)
        process = subprocess.Popen(list(argv), stdin=slave, stdout=slave, stderr=slave,
                                   env={**os.environ, **env}, cwd="/", start_new_session=True,
                                   close_fds=True)
        os.close(slave)
        slave = None
        os.set_blocking(master, False)
        selector.register(master, selectors.EVENT_READ)
        selector.register(input_descriptor, selectors.EVENT_READ)
        deadline = monotonic() + timeout
        while True:
            if not continuing():
                return "cancelled"
            if monotonic() >= deadline:
                return "expired"
            for key, _ in selector.select(0.25):
                if key.fd == input_descriptor:
                    data = os.read(input_descriptor, 2048)
                    if data:
                        os.write(master, data)
                else:
                    try:
                        data = os.read(master, 4096)
                    except OSError:
                        data = b""
                    if data:
                        output(decoder.decode(data))
                    else:
                        selector.unregister(master)
            if process.poll() is not None and master not in selector.get_map():
                return "completed" if process.returncode == 0 else "failed"
    finally:
        selector.close()
        if process is not None:
            try:
                os.killpg(process.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                process.wait(timeout=2)
            except subprocess.TimeoutExpired:
                pass
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            process.wait()
        for descriptor in (master, slave, input_descriptor):
            if descriptor is not None:
                os.close(descriptor)
        Path(input_path).unlink(missing_ok=True)


def write_pipe(path, value):
    descriptor = os.open(path, os.O_WRONLY | os.O_NONBLOCK | os.O_NOFOLLOW)
    try:
        if not stat.S_ISFIFO(os.fstat(descriptor).st_mode):
            raise OSError("not a pipe")
        data = value.encode("ascii")
        if len(data) > 1024 or os.write(descriptor, data) != len(data):
            raise OSError("input could not be delivered")
    finally:
        os.close(descriptor)


# ---------------------------------------------------------------------------------------------
# Logging


def log(msg: str, *, file: str = "airship.log") -> None:
    """Append one timestamped line to `logs/<file>`. Never raises."""
    try:
        from . import paths

        p = paths.log_file(file)
        p.parent.mkdir(parents=True, exist_ok=True)
        stamp = _dt.datetime.fromtimestamp(now_f()).strftime("%Y-%m-%d %H:%M:%S")
        from .secrets import redact
        line = redact(f"{stamp} [{os.getpid()}] {msg.rstrip()}\n")
        with open(p, "a", encoding="utf-8") as fh:
            fh.write(line)
    except Exception:
        pass


def log_exception(context: str) -> str:
    """Log the current exception with traceback; returns the log path (for `details.log`)."""
    log(f"{context}\n{traceback.format_exc().rstrip()}")
    try:
        from . import paths

        return str(paths.log_file())
    except Exception:
        return ""


def _record_notification(event: dict) -> dict | None:
    """Shared sequence and dedupe storage for config pushes and service notifications."""
    from . import paths, store
    file = paths.state_dir() / "notified.json"
    with store.locked(store.lock_path(file)), store.locked(store.lock_path(paths.events_file())):
        doc = store.read_json(file, {}) or {}
        keys = doc.setdefault("keys", {})
        if event["key"] in keys:
            return None
        tail = store.read_jsonl(paths.events_file(), limit=1)
        seq = max(int(doc.get("seq") or 0), int(tail[-1].get("seq", 0)) if tail else 0) + 1
        event = {**event, "seq": seq}
        doc["seq"] = seq
        keys[event["key"]] = event["ts"]
        store.append_jsonl(paths.events_file(), event)
        store.write_json(file, doc)
        return event


# ---------------------------------------------------------------------------------------------
# Text and parsing

_WS = re.compile(r"\s+")


def one_line(s: Any, limit: int = 200) -> str:
    """Collapse whitespace to single spaces and cut to `limit` characters (with an ellipsis)."""
    text = _WS.sub(" ", str(s if s is not None else "")).strip()
    if limit and len(text) > limit:
        return text[: max(0, limit - 1)].rstrip() + "…"
    return text


_SAFE_BAD = re.compile(r"[^A-Za-z0-9_-]+")


def safe_name(s: str, *, limit: int = 40, fallback: str = "unit") -> str:
    """Turn arbitrary text into a valid unit name (`^[A-Za-z0-9][A-Za-z0-9_-]{0,39}$`)."""
    name = _SAFE_BAD.sub("-", str(s or "")).strip("-_")
    name = re.sub(r"-{2,}", "-", name)[:limit].rstrip("-_")
    return name if name else fallback


def slugify(s: str, limit: int = 24) -> str:
    """Lowercase slug for templates (`{{slug}}`)."""
    return safe_name(str(s).lower(), limit=limit, fallback="x").lower()


_TOKENS = re.compile(r"^\s*([0-9]+(?:\.[0-9]+)?)\s*([kKmM]?)\s*$")
_PCT = re.compile(r"^\s*([0-9]+(?:\.[0-9]+)?)\s*%\s*$")


def parse_tokens(s: str | int | float) -> tuple[str, float | int]:
    """Parse a context limit: `350k`/`350000`/`1m` → ("tokens", int); `70%`/`0.7` → ("pct", 70.0).

    A bare number below 1 is a fraction of the window. Raises usage `invalid_ctx_limit`.
    Range checks against a model's window are the caller's (core/models)."""
    if isinstance(s, bool):
        raise errors.usage(f"invalid context limit: {s!r}", "invalid_ctx_limit")
    if isinstance(s, (int, float)):
        s = repr(s)
    text = str(s).strip()
    m = _PCT.match(text)
    if m:
        pct = float(m.group(1))
        if not 0 < pct <= 100:
            raise errors.usage(f"context limit percentage out of range: {text}", "invalid_ctx_limit",
                               hint="use a value between 1% and 100%")
        return ("pct", pct)
    m = _TOKENS.match(text)
    if not m:
        raise errors.usage(f"invalid context limit: {text!r}", "invalid_ctx_limit",
                           hint="use tokens (350k, 350000) or a share of the window (70%, 0.7)")
    num, unit = float(m.group(1)), m.group(2).lower()
    if not unit and num < 1:
        if num <= 0:
            raise errors.usage(f"invalid context limit: {text!r}", "invalid_ctx_limit")
        return ("pct", round(num * 100, 4))
    mult = {"": 1, "k": 1_000, "m": 1_000_000}[unit]
    value = int(round(num * mult))
    if value <= 0:
        raise errors.usage(f"invalid context limit: {text!r}", "invalid_ctx_limit")
    return ("tokens", value)


_DURATION = re.compile(r"^\s*([0-9]+(?:\.[0-9]+)?)\s*(ms|s|m|h|d)?\s*$")


def parse_duration(s: str | int | float) -> float:
    """`90`, `90s`, `5m`, `2h`, `1d`, `250ms` → seconds. Raises usage `invalid_value`."""
    if isinstance(s, (int, float)) and not isinstance(s, bool):
        return float(s)
    m = _DURATION.match(str(s))
    if not m:
        raise errors.usage(f"invalid duration: {s!r}", "invalid_value", hint="e.g. 90, 90s, 5m, 2h")
    mult = {None: 1, "ms": 0.001, "s": 1, "m": 60, "h": 3600, "d": 86400}[m.group(2)]
    return float(m.group(1)) * mult


def iso_epoch(s: str | None) -> int | None:
    """ISO-8601 timestamp (with `Z` or an offset; naive = UTC) → Unix seconds; None if unparseable."""
    if not s:
        return None
    text = str(s).strip().replace("Z", "+00:00")
    try:
        d = _dt.datetime.fromisoformat(text)
    except ValueError:
        return None
    if d.tzinfo is None:
        d = d.replace(tzinfo=_dt.timezone.utc)
    return int(d.timestamp())


def ago(ts: float | int | None, ref: float | int | None = None) -> str:
    """Compact age: `now`, `45s`, `12m`, `3h`, `5d`. '' for None."""
    if ts is None:
        return ""
    delta = int((ref if ref is not None else now()) - ts)
    if delta < 5:
        return "now"
    for unit, size in (("d", 86400), ("h", 3600), ("m", 60)):
        if delta >= size:
            return f"{delta // size}{unit}"
    return f"{delta}s"


_VERSION = re.compile(r"(\d+(?:\.\d+)*)")


def version_tuple(s: str | None) -> tuple[int, ...]:
    """First dotted number in `s`: `tmux 3.5a` → (3, 5); `1.0.0.dev0` → (1, 0, 0); '' → ()."""
    if not s:
        return ()
    m = _VERSION.search(str(s))
    return tuple(int(p) for p in m.group(1).split(".")) if m else ()


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: str | os.PathLike, *, chunk: int = 1 << 20) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        while True:
            block = fh.read(chunk)
            if not block:
                break
            h.update(block)
    return h.hexdigest()


def path_digest(path: str | os.PathLike) -> str:
    """Digest of one path that covers content and mode: `sha256:<hex>:<octal mode>` for a file,
    `link:<target>` for a symlink, `dir:<octal mode>` for a directory, `missing` if absent."""
    p = os.fspath(path)
    try:
        st = os.lstat(p)
    except FileNotFoundError:
        return "missing"
    if stat.S_ISLNK(st.st_mode):
        return "link:" + os.readlink(p)
    mode = stat.S_IMODE(st.st_mode)
    if stat.S_ISDIR(st.st_mode):
        return f"dir:{mode:o}"
    return f"sha256:{sha256_file(p)}:{mode:o}"


def tail_text(path: str | os.PathLike, lines: int = 20, *, max_bytes: int = 256 * 1024) -> str:
    """Last `lines` lines of a text file (reads at most `max_bytes` from the end). '' if absent."""
    try:
        with open(path, "rb") as fh:
            fh.seek(0, os.SEEK_END)
            size = fh.tell()
            fh.seek(max(0, size - max_bytes))
            data = fh.read()
    except OSError:
        return ""
    text = data.decode("utf-8", errors="replace")
    parts = text.splitlines()
    return "\n".join(parts[-lines:]) if lines > 0 else ""


# ---------------------------------------------------------------------------------------------
# Minimal JSON Schema check (the draft 2020-12 subset airship's own schemas use)


def schema_errors(schema: dict, instance: Any, *, root: dict | None = None,
                  path: str = "$") -> list[str]:
    """Validate `instance` against `schema`. Supports type, enum, const, properties, required,
    additionalProperties, items, prefixItems, anyOf, oneOf, allOf, $ref (local `#/$defs/…`),
    pattern, minimum, maximum, minLength, maxLength, minItems, maxItems. Returns error strings."""
    root = root if root is not None else schema
    out: list[str] = []
    if schema is True or schema == {}:
        return out
    if schema is False:
        return [f"{path}: not allowed"]
    if "$ref" in schema:
        ref = schema["$ref"]
        if not ref.startswith("#/"):
            return [f"{path}: unsupported $ref {ref}"]
        target: Any = root
        for part in ref[2:].split("/"):
            target = target.get(part) if isinstance(target, dict) else None
        if target is None:
            return [f"{path}: unresolved $ref {ref}"]
        out += schema_errors(target, instance, root=root, path=path)
    t = schema.get("type")
    if t is not None:
        types_ = t if isinstance(t, list) else [t]
        if not any(_type_ok(x, instance) for x in types_):
            return out + [f"{path}: expected {'/'.join(types_)}, got {type(instance).__name__}"]
    if "enum" in schema and instance not in schema["enum"]:
        out.append(f"{path}: {instance!r} not in {schema['enum']}")
    if "const" in schema and instance != schema["const"]:
        out.append(f"{path}: expected {schema['const']!r}")
    if isinstance(instance, str):
        if "pattern" in schema and not re.search(schema["pattern"], instance):
            out.append(f"{path}: {instance!r} does not match {schema['pattern']}")
        if "minLength" in schema and len(instance) < schema["minLength"]:
            out.append(f"{path}: shorter than {schema['minLength']}")
        if "maxLength" in schema and len(instance) > schema["maxLength"]:
            out.append(f"{path}: longer than {schema['maxLength']}")
    if isinstance(instance, (int, float)) and not isinstance(instance, bool):
        if "minimum" in schema and instance < schema["minimum"]:
            out.append(f"{path}: below {schema['minimum']}")
        if "maximum" in schema and instance > schema["maximum"]:
            out.append(f"{path}: above {schema['maximum']}")
    if isinstance(instance, dict):
        props = schema.get("properties", {})
        for req in schema.get("required", []):
            if req not in instance:
                out.append(f"{path}: missing {req!r}")
        for k, v in instance.items():
            if k in props:
                out += schema_errors(props[k], v, root=root, path=f"{path}.{k}")
            else:
                ap = schema.get("additionalProperties", True)
                if ap is False:
                    out.append(f"{path}: unexpected key {k!r}")
                elif isinstance(ap, dict):
                    out += schema_errors(ap, v, root=root, path=f"{path}.{k}")
    if isinstance(instance, list):
        if "minItems" in schema and len(instance) < schema["minItems"]:
            out.append(f"{path}: fewer than {schema['minItems']} items")
        if "maxItems" in schema and len(instance) > schema["maxItems"]:
            out.append(f"{path}: more than {schema['maxItems']} items")
        prefix = schema.get("prefixItems", [])
        for i, v in enumerate(instance):
            sub = prefix[i] if i < len(prefix) else schema.get("items")
            if sub is not None:
                out += schema_errors(sub, v, root=root, path=f"{path}[{i}]")
    for key in ("anyOf", "oneOf"):
        if key in schema:
            results = [schema_errors(s, instance, root=root, path=path) for s in schema[key]]
            passing = sum(1 for r in results if not r)
            if passing == 0 or (key == "oneOf" and passing > 1):
                out.append(f"{path}: does not match {key}"
                           + (f" ({results[0][0]})" if results and results[0] else ""))
    for s in schema.get("allOf", []):
        out += schema_errors(s, instance, root=root, path=path)
    return out


def _type_ok(t: str, v: Any) -> bool:
    if t == "object":
        return isinstance(v, dict)
    if t == "array":
        return isinstance(v, list)
    if t == "string":
        return isinstance(v, str)
    if t == "integer":
        return isinstance(v, int) and not isinstance(v, bool)
    if t == "number":
        return isinstance(v, (int, float)) and not isinstance(v, bool)
    if t == "boolean":
        return isinstance(v, bool)
    if t == "null":
        return v is None
    return False
