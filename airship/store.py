"""Locked, atomic JSON state files (00-architecture.md §3.6, §5).

`write_json` = write tmp → fsync file → rename → fsync dir. Shared files are changed with
`update_json`, a locked read-modify-write. `locked` is re-entrant within one thread, so a
function holding a unit's lock may call another that takes the same lock.
"""

from __future__ import annotations

import contextlib
import copy
import fcntl
import json
import os
import tempfile
import threading
from pathlib import Path
from typing import Any, Callable, Iterator

FILE_MODE = 0o600

_held = threading.local()


def lock_path(path: str | os.PathLike) -> Path:
    """The lock file guarding `path` (`<path>.lock`)."""
    return Path(f"{os.fspath(path)}.lock")


def read_json(path: str | os.PathLike, default: Any = None) -> Any:
    """Parsed JSON, or a copy of `default` when the file is missing, empty or invalid."""
    try:
        with open(path, "r", encoding="utf-8") as fh:
            text = fh.read()
    except (FileNotFoundError, NotADirectoryError, IsADirectoryError):
        return copy.deepcopy(default)
    if not text.strip():
        return copy.deepcopy(default)
    try:
        return json.loads(text)
    except ValueError:
        return copy.deepcopy(default)


def _fsync_dir(d: Path) -> None:
    try:
        fd = os.open(d, os.O_RDONLY)
    except OSError:
        return
    try:
        os.fsync(fd)
    except OSError:
        pass
    finally:
        os.close(fd)


def write_bytes(path: str | os.PathLike, data: bytes, *, mode: int = FILE_MODE) -> None:
    """Atomically replace `path` with `data` (tmp in the same dir, fsync, rename, fsync dir)."""
    p = Path(path)
    p.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp = tempfile.mkstemp(prefix=f".{p.name}.", suffix=".tmp", dir=p.parent)
    try:
        with os.fdopen(fd, "wb") as fh:
            fh.write(data)
            fh.flush()
            os.fsync(fh.fileno())
        os.chmod(tmp, mode)
        os.replace(tmp, p)
    except BaseException:
        with contextlib.suppress(OSError):
            os.unlink(tmp)
        raise
    _fsync_dir(p.parent)


def write_json(path: str | os.PathLike, data: Any, *, mode: int = FILE_MODE) -> None:
    """Atomically write `data` as JSON (sorted keys off, 2-space indent, trailing newline)."""
    from .secrets import redact
    text = json.dumps(redact(data), indent=2, ensure_ascii=False) + "\n"
    write_bytes(path, text.encode("utf-8"), mode=mode)


def write_text(path: str | os.PathLike, text: str, *, mode: int = FILE_MODE) -> None:
    from .secrets import redact
    write_bytes(path, redact(text).encode("utf-8"), mode=mode)


@contextlib.contextmanager
def locked(path: str | os.PathLike) -> Iterator[None]:
    """Hold an exclusive `flock` on the lock file `path` (created if missing).

    Pass the lock file itself (e.g. `paths.state_dir()/"tick.lock"`); for a data file use
    `locked(lock_path(data_file))`, which is what `update_json` does."""
    key = os.path.abspath(os.fspath(path))
    held: dict[str, int] = getattr(_held, "locks", None) or {}
    _held.locks = held
    if key in held:
        held[key] += 1
        try:
            yield
        finally:
            held[key] -= 1
        return
    Path(key).parent.mkdir(parents=True, exist_ok=True)
    fd = os.open(key, os.O_RDWR | os.O_CREAT, FILE_MODE)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        held[key] = 1
        try:
            yield
        finally:
            del held[key]
            fcntl.flock(fd, fcntl.LOCK_UN)
    finally:
        os.close(fd)


def update_json(path: str | os.PathLike, fn: Callable[[Any], Any], *, default: Any = None) -> Any:
    """Locked read-modify-write. `fn` gets the current value (or a copy of `default`) and returns
    the new value; returning None keeps the (possibly mutated) value it was given. The new value
    is written atomically and returned."""
    with locked(lock_path(path)):
        current = read_json(path, {} if default is None else default)
        result = fn(current)
        value = current if result is None else result
        write_json(path, value)
        return value


def append_jsonl(path: str | os.PathLike, obj: Any) -> None:
    """Append one JSON line, under an exclusive flock on the file itself (one write call)."""
    p = Path(path)
    p.parent.mkdir(parents=True, exist_ok=True)
    from .secrets import redact
    line = (json.dumps(redact(obj), ensure_ascii=False, separators=(",", ":")) + "\n").encode("utf-8")
    fd = os.open(p, os.O_WRONLY | os.O_APPEND | os.O_CREAT, FILE_MODE)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        try:
            os.write(fd, line)
        finally:
            fcntl.flock(fd, fcntl.LOCK_UN)
    finally:
        os.close(fd)


def read_jsonl(path: str | os.PathLike, *, limit: int | None = None) -> list[Any]:
    """Every parseable line (the last `limit` when given); torn or invalid lines are skipped."""
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as fh:
            lines = fh.read().splitlines()
    except FileNotFoundError:
        return []
    if limit is not None:
        lines = lines[-limit:] if limit > 0 else []
    out = []
    for ln in lines:
        if not ln.strip():
            continue
        try:
            out.append(json.loads(ln))
        except ValueError:
            continue
    return out


@contextlib.contextmanager
def sqlite_index(path: str | os.PathLike):
    """Private, transactional derived index. SQLite serializes writers with a bounded wait."""
    import sqlite3
    p = Path(path)
    p.parent.mkdir(parents=True, exist_ok=True)
    db = sqlite3.connect(p, timeout=0.25)
    os.chmod(p, FILE_MODE)
    try:
        with db:
            yield db
    finally:
        db.close()
