"""Install bookkeeping and subprocess probes."""
from __future__ import annotations

import hashlib
import json
import os
import shlex
import subprocess
import sys
import time
from pathlib import Path

from .. import errors, paths, store


def _digest(path):
    p = Path(path)
    if p.is_symlink():
        return "symlink:" + os.readlink(p)
    if p.is_file():
        return "sha256:" + hashlib.sha256(p.read_bytes()).hexdigest()
    digest = hashlib.sha256()
    for child in sorted(p.rglob("*")):
        if child.is_symlink():
            digest.update(child.relative_to(p).as_posix().encode() + b"\0" + os.readlink(child).encode())
        elif child.is_file():
            digest.update(child.relative_to(p).as_posix().encode() + b"\0" + child.read_bytes())
    return "sha256:" + digest.hexdigest()


def _record(kind, path, **extra):
    p = Path(path).expanduser().absolute()
    if p.is_relative_to(paths.home()):
        return
    entry = {"kind": kind, "path": str(p), "written_at": int(time.time()), **extra}
    if p.exists() and not p.is_symlink():
        entry.setdefault("digest", _digest(p))
    def change(data):
        data.setdefault("version", 1)
        rows = data.setdefault("outside", [])
        rows[:] = [r for r in rows if (r.get("kind"), r.get("path"), r.get("key")) != (kind, str(p), extra.get("key"))]
        rows.append(entry)
    store.update_json(paths.install_file(), change)


def _probe_python(executable):
    if sys.platform == "darwin" and str(executable) == "/usr/bin/python3":
        try:
            if subprocess.run(["xcode-select", "-p"], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                              stderr=subprocess.DEVNULL, timeout=5).returncode:
                return None
        except (OSError, subprocess.TimeoutExpired):
            return None
    try:
        proc = subprocess.run([str(executable), "-c", "import json,sys; print(json.dumps([list(sys.version_info[:3]),sys.executable]))"],
                              stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=10)
        version, absolute = json.loads(proc.stdout)
        if proc.returncode == 0 and tuple(version) >= (3, 12) and os.path.isabs(absolute):
            return str(executable) if os.path.isabs(executable) and os.path.realpath(executable) == os.path.realpath(absolute) else absolute
    except (OSError, ValueError, TypeError, subprocess.TimeoutExpired):
        pass
    return None


def _wrapper(python, archive):
    return "#!/bin/sh\nexec " + shlex.quote(python) + " " + shlex.quote(str(archive)) + ' "$@"\n'


def _external_files():
    return [r["path"] for r in store.read_json(paths.install_file(), {}).get("outside", []) if r.get("path")]


def _matches_digest(path, digest):
    return bool(digest) and _digest(path).removeprefix("sha256:") == digest.removeprefix("sha256:")
