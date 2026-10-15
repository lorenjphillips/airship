"""Bounded ignored-file selection and safe tar carriers."""
from __future__ import annotations

import fnmatch
import os
from pathlib import Path
import tarfile
import tempfile

from .. import errors, store, util
from ..repo.git import z

SKIP: tuple[str, ...] = tuple("node_modules .venv venv __pycache__ .pytest_cache .mypy_cache .ruff_cache .tox .nox .turbo .next .nuxt .svelte-kit .parcel-cache .cache dist build out coverage .gradle .build DerivedData Pods .terraform .dart_tool .DS_Store".split())
_TAGS = ("CACHEDIR.TAG", "pyvenv.cfg", ".package-lock.json", ".yarn-state.yml")
_CONDITIONAL = {"target": ("Cargo.toml",), "vendor": ("composer.json", "go.mod"),
                "deps": ("mix.exs",), "_build": ("mix.exs",)}


def _safe_rel(rel: str) -> str:
    p = Path(rel)
    if p.is_absolute() or ".." in p.parts or not p.parts:
        raise errors.refused("unsafe archive path", "preflight_failed", details={"path": rel})
    return p.as_posix()


def _skipped(root: str, rel: str, skip: list[str]) -> bool:
    bits = Path(rel).parts
    for i, part in enumerate(bits):
        if part in SKIP:
            return True
        if part in _CONDITIONAL:
            parent = Path(root).joinpath(*bits[:i])
            if any((parent / m).exists() for m in _CONDITIONAL[part]):
                return True
    return any(fnmatch.fnmatch(rel.rstrip("/"), p.rstrip("/")) or
               fnmatch.fnmatch(rel, p.rstrip("/") + "/**") for p in skip)


def _walk(root: str, rel: str, skip: list[str], limit: int = 2000) -> tuple[list[str], str]:
    p = Path(root) / rel
    if _skipped(root, rel, skip):
        return [], "rebuilt"
    if p.is_symlink() or p.is_file():
        return [rel], ""
    files = []
    for top, dirs, names in os.walk(p, followlinks=False):
        dirs.sort()
        if any(tag in names for tag in _TAGS):
            return [], "generated directory"
        for name in sorted(names) + [d for d in dirs if os.path.islink(os.path.join(top, d))]:
            full = os.path.join(top, name)
            r = os.path.relpath(full, root)
            if not _skipped(root, r, skip):
                files.append(r)
                if len(files) > limit:
                    return [], "looks generated"
        dirs[:] = [d for d in dirs if not _skipped(root, os.path.relpath(os.path.join(top, d), root), skip)
                   and not os.path.islink(os.path.join(top, d))]
    return files, ""


def select_ignored(root: str, *, carry: list[str], skip: list[str], max_mb: float) -> dict:
    selected, omitted = [], []
    names = z(root, "ls-files", "--others", "--ignored", "--exclude-standard", "--directory", "-z")
    # Explicit carry globs add ignored matches without bypassing the generated-dir safety rules.
    for pattern in carry:
        names += z(root, "ls-files", "--others", "--ignored", "--exclude-standard", "-z", "--", pattern)
    for rel in sorted(set(names)):
        files, why = _walk(root, rel, skip)
        if why:
            omitted.append({"path": rel, "why": why})
        for file in files:
            size = os.lstat(os.path.join(root, file)).st_size
            if size > max_mb * 1e6:
                omitted.append({"path": file, "why": "over per-file cap"})
            else:
                selected.append(file)
    selected = sorted(set(selected))
    return {"carry": selected, "not_carried": omitted,
            "mb": sum(os.lstat(os.path.join(root, p)).st_size for p in selected) / 1e6}


def build_tar(root: str, paths: list[str], out: str) -> dict:
    target = Path(out)
    target.parent.mkdir(parents=True, exist_ok=True)
    entries = []
    with tempfile.NamedTemporaryFile(dir=target.parent, delete=False) as fh:
        tmp = fh.name
    try:
        with tarfile.open(tmp, "w", format=tarfile.PAX_FORMAT, dereference=False) as tf:
            for rel in sorted(set(paths)):
                rel = _safe_rel(rel)
                p = Path(root) / rel
                if not p.is_symlink() and not p.is_file() and not p.is_dir():
                    raise errors.refused("only files, directories and symlinks can be carried", "preflight_failed")
                # Never descend through symlinks in an ancestor.
                if any((Path(root).joinpath(*Path(rel).parts[:i])).is_symlink()
                       for i in range(1, len(Path(rel).parts))):
                    raise errors.refused("archive path traverses a symlink", "preflight_failed")
                tf.add(p, arcname=rel, recursive=False)
                entries.append(rel)
        store.write_bytes(target, Path(tmp).read_bytes())
    finally:
        os.unlink(tmp)
    return {"bytes": target.stat().st_size, "sha256": util.sha256_file(target), "entries": entries}


def extract_tar(path: str, dest: str) -> list[str]:
    dest = os.path.realpath(dest)
    Path(dest).mkdir(parents=True, exist_ok=True)
    try:
        with tarfile.open(path, "r:*") as tf:
            members = tf.getmembers()
            names = [_safe_rel(m.name) for m in members]
            for m in members:
                if not (m.isfile() or m.isdir() or m.issym()):
                    raise errors.refused("unsupported archive member", "preflight_failed")
                tarfile.data_filter(m, dest)
                p = Path(dest) / m.name
                if any(parent.is_symlink() for parent in [p, *p.parents]
                       if os.path.commonpath([str(parent), dest]) == dest):
                    raise errors.refused("archive would overwrite a symlink", "preflight_failed")
            tf.extractall(dest, members=members, filter="data")
            # data_filter strips executable and group bits; restore regular file modes only.
            for m in members:
                if m.isfile():
                    os.chmod(Path(dest) / m.name, m.mode & 0o777)
    except (tarfile.TarError, OSError) as e:
        raise errors.refused(f"unsafe or invalid archive: {e}", "preflight_failed") from e
    return names


def remap_symlink(target: str, path_map: dict[str, str]) -> str:
    if not os.path.isabs(target):
        return target
    from .prompt import map_path
    return map_path(target, path_map)


def case_collisions(paths: list[str]) -> list[list[str]]:
    import unicodedata
    groups = {}
    for path in paths:
        # Parent directories can collide even when their leaf filenames do not.
        parts = Path(path).parts
        for n in range(1, len(parts) + 1):
            p = "/".join(parts[:n])
            groups.setdefault(unicodedata.normalize("NFC", p).casefold(), set()).add(p)
    return [sorted(g) for _, g in sorted(groups.items()) if len(g) > 1]
