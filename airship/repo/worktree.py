"""cwd strategies and owned worktrees; removal always checks content first."""
from __future__ import annotations

import os
from pathlib import Path
import stat

from .. import errors, paths, util
from . import checkout
from .git import _index_tree, _toplevel, _try, git, out, z
from .identity import _remote_urls, default_branch, identity

STRATEGIES = ("caller", "repo", "worktree", "none")


def _no_default_branch(repo: str, remote: str | None) -> errors.AirshipError:
    remotes = sorted(_remote_urls(repo)) if repo else []
    name = remote or (remotes[0] if remotes else None)
    if name:
        hint = f"run git remote set-head {name} --auto"
    else:
        hint = "add a remote (git remote add origin <url>) and fetch it, or start from a clone"
    return errors.refused("worktree base @default needs a remote with a known default branch",
                          "requirement_missing", hint=hint,
                          details={"repo": repo or None, "remote": name})


def prepare(ctx, strategy: str, opts: dict) -> tuple[str, bool]:
    if strategy not in STRATEGIES:
        raise errors.usage("unknown cwd strategy", "invalid_value")
    name = opts.get("name") or opts.get("unit")
    if name is not None:
        paths.unit_dir(name)
    if strategy == "none":
        p = paths.unit_dir(name)
        p.mkdir(parents=True, exist_ok=True)
        return str(p), False
    cwd = os.path.realpath(os.path.expanduser(opts.get("cwd") or paths.default_cwd()))
    if strategy == "caller":
        if not os.path.isdir(cwd):
            raise errors.usage("cwd does not exist", "invalid_value")
        owner = checkout._owned(_toplevel(cwd) or cwd)
        return cwd, bool(owner and owner.get("unit") == name)
    root = _toplevel(cwd)
    ident = opts.get("repo") or (identity(root) if root else {})
    if not isinstance(ident, dict):
        ident = identity(ident)
    repo = checkout.resolve(ctx, ident) or root
    if not repo:
        repo = checkout.ensure_mirror(ctx, ident)
    if strategy == "repo":
        if _try(repo, "rev-parse", "--is-bare-repository") == "true":
            raise errors.refused("repo strategy needs a working checkout", "requirement_missing")
        return repo, False
    settings = {**opts, **(opts.get("worktree") or {})}
    base = settings.get("base") or "HEAD"
    if base == "@default":
        branch = default_branch(repo)
        remote = ident.get("upstream_remote")
        if not branch or not remote:
            raise _no_default_branch(repo, remote)
        base = f"refs/remotes/{remote}/{branch}"
    for ref in settings.get("fetch") or []:
        out(repo, "fetch", ident.get("upstream_remote") or "origin", ref)
    path = paths.worktrees_dir() / util.safe_name(ident.get("name") or identity(repo)["name"]) / name
    record = checkout._owned(str(path))
    if path.exists():
        if record and record.get("unit") == name and not _try(str(path), "status", "--porcelain"):
            return str(path), True
        raise errors.refused("worktree path is taken", "already_exists")
    path.parent.mkdir(parents=True, exist_ok=True)
    branch = settings.get("branch")
    args = ["worktree", "add", "--quiet"]
    created = None
    if settings.get("detach") or not branch:
        args += ["--detach", str(path), base]
    elif _try(repo, "rev-parse", "--verify", "refs/heads/" + branch):
        holder = checkout.branch_holder(repo, branch)
        if holder:
            raise errors.refused("branch is already checked out", "already_exists", details={"path": holder})
        if settings.get("reuse") != "branch":
            raise errors.refused("branch already exists; use reuse=branch", "already_exists")
        args += [str(path), branch]
    else:
        args += ["-b", branch, str(path), base]
        created = branch
    out(repo, *args)
    checkout._record_owned(str(path), name, repo, created)
    return str(path), True


def _digest(path: str) -> str:
    pieces = [("HEAD", _try(path, "rev-parse", "HEAD")),
              ("index", _index_tree(path)), ("bits", _try(path, "ls-files", "-v", "-z"))]
    for top, dirs, files in os.walk(path, followlinks=False):
        dirs[:] = sorted(d for d in dirs if d != ".git")
        pieces.append((os.path.relpath(top, path), util.path_digest(top)))
        links = [d for d in dirs if os.path.islink(os.path.join(top, d))]
        for f in sorted(files + links):
            if f == ".git":
                continue
            full = os.path.join(top, f)
            info = os.lstat(full)
            digest = util.path_digest(full) if (stat.S_ISREG(info.st_mode) or stat.S_ISLNK(info.st_mode)) else f"special:{info.st_mode}:{info.st_ino}:{info.st_mtime_ns}"
            pieces.append((os.path.relpath(full, path), digest))
    import json
    return util.sha256_bytes(json.dumps(pieces, ensure_ascii=True).encode())


def remove_if_unchanged(path: str, digest: str) -> bool:
    if not checkout._owned(path) or not os.path.isdir(path) or _digest(path) != digest:
        return False
    repo = checkout._owned(path)["repo"]
    p = git(repo, "worktree", "remove", "--force", path)
    if p.ok:
        checkout._forget_owned(path)
    return p.ok
