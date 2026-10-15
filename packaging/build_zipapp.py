#!/usr/bin/env python3
"""Build dist/airship.pyz: the whole `airship` package as one reproducible zipapp.

    python3 packaging/build_zipapp.py [--out dist/airship.pyz] [--version-override X.Y.Z] [--with-installer]

The archive is deterministic (sorted entries, fixed timestamps), so the same tree always
gives the same sha256, which is written to SHA256SUMS next to it. `--with-installer` also
copies install.sh beside it and lists it in SHA256SUMS (the release asset set). The version
inside the archive is `airship.VERSION`; `--version-override` is for the version-skew tests
and is honoured only with AIRSHIP_TEST=1.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import re
import stat
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PKG = ROOT / "airship"
FIXED_TIME = (1980, 1, 1, 0, 0, 0)
SKIP_DIRS = {"__pycache__", ".mypy_cache", ".ruff_cache"}
SKIP_SUFFIXES = {".pyc", ".pyo"}
SKIP_NAMES = {".DS_Store"}

ENTRY = '''import sys
if sys.version_info < (3, 12):
    sys.stderr.write("airship needs Python 3.12 or newer; this is %d.%d (%s)\\n"
                     % (sys.version_info[0], sys.version_info[1], sys.executable))
    sys.exit(1)
from airship.cli.main import main
sys.exit(main())
'''


def package_files() -> list[Path]:
    out = []
    for p in sorted(PKG.rglob("*")):
        rel = p.relative_to(ROOT)
        if any(part in SKIP_DIRS for part in rel.parts) or p.name in SKIP_NAMES:
            continue
        if p.is_file() and p.suffix not in SKIP_SUFFIXES:
            out.append(p)
    return out


def _info(name: str, mode: int) -> zipfile.ZipInfo:
    zi = zipfile.ZipInfo(name, date_time=FIXED_TIME)
    zi.compress_type = zipfile.ZIP_DEFLATED
    zi.external_attr = (stat.S_IFREG | mode) << 16
    zi.create_system = 3
    return zi


def build(out: Path, version_override: str | None = None, *, with_installer: bool = False) -> str:
    if version_override and os.environ.get("AIRSHIP_TEST") != "1":
        raise SystemExit("--version-override needs AIRSHIP_TEST=1")
    out.parent.mkdir(parents=True, exist_ok=True)
    tmp = out.with_suffix(out.suffix + ".tmp")
    with open(tmp, "wb") as fh:
        fh.write(b"#!/usr/bin/env python3\n")
        with zipfile.ZipFile(fh, "w") as zf:
            zf.writestr(_info("__main__.py", 0o644), ENTRY)
            for p in package_files():
                rel = p.relative_to(ROOT).as_posix()
                data = p.read_bytes()
                if version_override and rel == "airship/__init__.py":
                    data = re.sub(rb'VERSION = "[^"]*"', f'VERSION = "{version_override}"'.encode(),
                                  data, count=1)
                mode = 0o755 if os.access(p, os.X_OK) else 0o644
                zf.writestr(_info(rel, mode), data)
    os.chmod(tmp, 0o755)
    os.replace(tmp, out)
    digest = hashlib.sha256(out.read_bytes()).hexdigest()
    sums = f"{digest}  {out.name}\n"
    if with_installer:
        installer = out.parent / "install.sh"
        installer.write_bytes((ROOT / "install.sh").read_bytes())
        os.chmod(installer, 0o755)
        sums += f"{hashlib.sha256(installer.read_bytes()).hexdigest()}  install.sh\n"
    (out.parent / "SHA256SUMS").write_text(sums)
    return digest


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Build the airship zipapp.")
    ap.add_argument("--out", type=Path, default=ROOT / "dist" / "airship.pyz")
    ap.add_argument("--version-override", metavar="X.Y.Z")
    ap.add_argument("--with-installer", action="store_true", help="also ship install.sh and list it in SHA256SUMS")
    a = ap.parse_args(argv)
    digest = build(a.out, a.version_override, with_installer=a.with_installer)
    print(f"{a.out}  sha256:{digest}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
