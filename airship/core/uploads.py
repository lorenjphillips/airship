"""`airship upload`: copy local files to a host's `uploads/` dir (cli.md §6.6).

The controller packs the inputs into one tar stream and sends it to `_upload` on the target host
through `transport.call`; the host extracts it into a new directory under `uploads_dir()`. On the
local host nothing is copied: the inputs are returned as absolute paths.
"""

from __future__ import annotations

import argparse
import calendar
import io
import os
import re
import secrets
import shutil
import stat
import tarfile
import time
from pathlib import Path, PurePosixPath
from typing import IO, Any

from .. import errors, inventory, paths, transport, util
from ..context import Ctx

MAX_BYTES = 512 * 1024 * 1024          # total payload per upload
RETENTION_S = 7 * 24 * 3600            # upload dirs older than this are removed by `_upload`
_DIR_RE = re.compile(r"^(\d{8}T\d{6}Z)-[0-9a-f]{6}$")
_STAMP = "%Y%m%dT%H%M%SZ"


# ---------------------------------------------------------------------------------------------
# Controller side


def _source(raw: str) -> Path:
    p = Path(os.path.abspath(os.path.expanduser(raw)))
    if not p.exists():
        raise errors.usage(f"no such file or directory: {raw}", "upload_source_missing",
                           details={"path": str(p)})
    if not (p.is_file() or p.is_dir()):
        raise errors.usage(f"not a regular file or directory: {raw}", "invalid_value",
                           details={"path": str(p)})
    return p


def _size(p: Path) -> int:
    """Bytes of regular files under `p` (symlinks inside directories are skipped)."""
    if p.is_file():
        return p.stat().st_size
    total = 0
    for root, _dirs, names in os.walk(p):
        for name in names:
            st = os.lstat(os.path.join(root, name))
            if stat.S_ISREG(st.st_mode):
                total += st.st_size
    return total


def _arcnames(sources: list[Path]) -> list[str]:
    """Top-level names in input order; a repeated name gets ` (2)`, ` (3)`, … before its suffix."""
    out: list[str] = []
    for p in sources:
        name = p.name or "upload"
        stem, suffix = (name, "") if p.is_dir() else (Path(name).stem, Path(name).suffix)
        n = 2
        while name in out:
            name = f"{stem} ({n}){suffix}"
            n += 1
        out.append(name)
    return out


def _member(ti: tarfile.TarInfo) -> tarfile.TarInfo | None:
    if not (ti.isreg() or ti.isdir()):
        return None                       # links and special files are not carried
    ti.uid = ti.gid = 0
    ti.uname = ti.gname = ""
    ti.mode &= 0o755
    return ti


def pack(sources: list[Path], names: list[str]) -> bytes:
    """One uncompressed tar of `sources` under the top-level `names` (same order)."""
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w", format=tarfile.PAX_FORMAT, dereference=True) as tar:
        def add(src, name):
            # Store hard-linked files as separate payloads. Walk explicitly so dereference
            # cannot also follow symbolic links inside an uploaded directory.
            if src.is_symlink():
                return
            tar.add(src, arcname=name, recursive=False, filter=_member)
            if src.is_dir():
                for child in sorted(src.iterdir()):
                    add(child, name + "/" + child.name)

        for src, name in zip(sources, names):
            add(Path(os.path.realpath(src)), name)
    return buf.getvalue()


def upload(cfg: Any, host: str, files: list[str], *, dry_run: bool = False) -> dict:
    """Copy `files` to `host`. Returns `{host, dir, paths}` (paths in input order);
    a dry run returns the plan `{host, dir: None, paths: [], bytes, names}` instead."""
    if not files:
        raise errors.usage("upload needs at least one file", "bad_args", hint="airship help upload")
    target = inventory.get(cfg, host).id
    sources = [_source(f) for f in files]
    local = inventory.is_local(cfg, target)
    if dry_run or not local:
        total = sum(_size(p) for p in sources)
        if total > MAX_BYTES:
            raise errors.refused(f"upload is {total} bytes; the limit is {MAX_BYTES} bytes",
                                 "upload_too_large", hint="send fewer or smaller files",
                                 details={"bytes": total, "limit": MAX_BYTES})
        if dry_run:
            return {"host": target, "dir": None, "paths": [], "bytes": total,
                    "names": _arcnames(sources)}
    if local:
        return {"host": target, "dir": None, "paths": [str(p) for p in sources]}
    names = _arcnames(sources)
    payload = pack(sources, names)
    return _upload_payload(cfg, target, payload)


def _upload_payload(cfg, target, payload):
    env = transport.call(cfg, target, ["_upload"], input=payload,
                         timeout=120 + len(payload) / (1024 * 1024))
    if not env.ok:
        raise errors.AirshipError.from_json(env.error or {})
    data = env.data or {}
    return {"host": target, "dir": data.get("dir"), "paths": list(data.get("paths") or [])}


def cmd_upload(ctx: Ctx, a: argparse.Namespace) -> dict:
    return upload(ctx.cfg, getattr(a, "host", None) or ctx.host_id, list(a.files or []),
                  dry_run=ctx.dry_run)


# ---------------------------------------------------------------------------------------------
# Host side


def sweep(now: float | None = None) -> list[str]:
    """Remove upload dirs older than RETENTION_S; only dirs named by `_upload` are touched."""
    root = paths.uploads_dir()
    now = util.now() if now is None else now
    removed: list[str] = []
    try:
        entries = list(root.iterdir())
    except OSError:
        return removed
    for entry in entries:
        m = _DIR_RE.match(entry.name)
        if not m or entry.is_symlink() or not entry.is_dir():
            continue
        try:
            created = calendar.timegm(time.strptime(m.group(1), _STAMP))
        except (ValueError, OverflowError):
            continue
        if now - created > RETENTION_S:
            shutil.rmtree(entry, ignore_errors=True)
            removed.append(entry.name)
    return removed


def _unsafe(name: str, why: str) -> errors.AirshipError:
    return errors.usage(f"unsafe archive member {name!r}: {why}", "invalid_value",
                        details={"member": name})


def _check_member(ti: tarfile.TarInfo, dest: Path) -> str:
    """The member's normalized relative name; raises for anything unsafe."""
    name = ti.name
    if not name or "\x00" in name or name.startswith("/") or "\\" in name:
        raise _unsafe(name, "absolute or malformed name")
    parts = [p for p in PurePosixPath(name).parts if p != "."]
    if not parts or ".." in parts:
        raise _unsafe(name, "path escapes the upload dir")
    if not (ti.isreg() or ti.isdir()):
        raise _unsafe(name, "links and special files are not accepted")
    resolved = (dest / Path(*parts)).resolve()
    if not resolved.is_relative_to(dest.resolve()):
        raise _unsafe(name, "path escapes the upload dir")
    return "/".join(parts)


def receive(stream: IO[bytes]) -> dict:
    """Extract one tar stream into a new dir under `uploads_dir()`. Returns `{dir, paths}`."""
    sweep()
    root = paths.uploads_dir()
    root.mkdir(parents=True, exist_ok=True, mode=0o700)
    stamp = time.strftime(_STAMP, time.gmtime(util.now()))
    dest = root / f"{stamp}-{secrets.token_hex(3)}"
    dest.mkdir(mode=0o700)
    tops: list[str] = []
    total = 0
    try:
        with tarfile.open(fileobj=stream, mode="r|") as tar:
            for ti in tar:
                rel = _check_member(ti, dest)
                total += ti.size if ti.isreg() else 0
                if total > MAX_BYTES:
                    raise errors.refused(f"upload exceeds {MAX_BYTES} bytes", "upload_too_large",
                                         details={"limit": MAX_BYTES})
                ti.name = rel
                tar.extract(ti, dest, filter="data")
                top = rel.split("/", 1)[0]
                if top not in tops:
                    tops.append(top)
        if not tops:
            raise errors.usage("empty upload archive", "invalid_value")
    except tarfile.TarError as exc:
        shutil.rmtree(dest, ignore_errors=True)
        raise errors.usage(f"invalid upload archive: {exc}", "invalid_value") from exc
    except BaseException:
        shutil.rmtree(dest, ignore_errors=True)
        raise
    return {"dir": str(dest), "paths": [str(dest / t) for t in tops]}


def cmd__upload(ctx: Ctx, a: argparse.Namespace) -> dict:
    if ctx.stdin is None:
        raise errors.usage("_upload reads a tar stream on stdin", "bad_args")
    if ctx.dry_run:
        return {"dir": None, "paths": []}
    return receive(ctx.stdin)
