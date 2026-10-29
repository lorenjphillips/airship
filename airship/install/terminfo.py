"""Install bundled terminal capabilities without replacing user-owned entries."""
from __future__ import annotations

from importlib import resources
from pathlib import Path
import shutil
import subprocess
import tempfile

from .. import paths, store
from . import _digest, _matches_digest, _record


def _install():
    tic = shutil.which("tic")
    if not tic:
        return
    root = Path.home() / ".terminfo"
    if root.is_symlink():
        return
    # Compile privately: tic chooses character or hexadecimal directories by platform.
    # ASSUMED(optional terminfo compilation failure must not block host initialization).
    with tempfile.TemporaryDirectory(prefix="airship-terminfo-") as tmp:
        staging = Path(tmp) / "compiled"
        source = Path(tmp) / "terminal.src"
        source.write_bytes(resources.files("airship.data").joinpath("xterm-ghostty.terminfo").read_bytes())
        try:
            result = subprocess.run([tic, "-x", "-o", str(staging), str(source)],
                                    stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                    stderr=subprocess.PIPE, timeout=10)
        except (OSError, subprocess.TimeoutExpired):
            return
        if result.returncode:
            return
        records = store.read_json(paths.install_file(), {}).get("outside", [])
        for compiled in sorted(staging.rglob("*")):
            if not compiled.is_file() or compiled.is_symlink():
                continue
            dest = root / compiled.relative_to(staging)
            owned = next((r for r in records if r.get("kind") == "terminfo" and r.get("path") == str(dest)), None)
            if any(p.is_symlink() for p in (dest, *dest.parents) if p == root or p.is_relative_to(root)):
                continue
            if dest.exists() and (not owned or not dest.is_file() or not _matches_digest(dest, owned.get("digest"))):
                continue
            parents = list((owned or {}).get("created_parents", []))
            parent = dest.parent
            while not parent.exists():
                if str(parent) not in parents:
                    parents.append(str(parent))
                parent = parent.parent
            store.write_bytes(dest, compiled.read_bytes())
            _record("terminfo", dest, digest=_digest(dest), created_parents=parents)
