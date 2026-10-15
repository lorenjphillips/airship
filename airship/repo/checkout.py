"""Host repo index, object stores and explicit executable trust."""
from __future__ import annotations

import os
from pathlib import Path

from .. import errors, paths, store, util
from .git import _main_checkout, _run, _toplevel, _try, git, out
from .identity import _same_repo, identity, normalize_url

_reach: dict[str, tuple[float, bool]] = {}


def register(root: str) -> None:
    ident = identity(root)
    if not ident.get("roots"):
        return
    root = os.path.realpath(root)
    def add(doc):
        rows = doc.setdefault("repos", [])
        row = next((r for r in rows if _same_repo(r["identity"], ident)), None)
        if row is None:
            row = {"identity": ident, "paths": []}
            rows.append(row)
        if root not in row["paths"]:
            row["paths"].append(root)
    store.update_json(paths.repos_index(), add)


def resolve(ctx, ident: dict) -> str | None:
    raw = getattr(ctx.cfg, "raw", ctx.cfg) or {}
    settings = (raw.get("hosts") or {}).get(ctx.host_id, {})
    candidates = []
    for url, path in (settings.get("repos") or {}).items():
        if normalize_url(url) in (ident.get("remotes") or {}).values():
            candidates.append(os.path.expanduser(path))
    for row in store.read_json(paths.repos_index(), {}).get("repos", []):
        if _same_repo(row.get("identity", {}), ident):
            candidates.extend(row.get("paths", []))
    rel = ident.get("home_rel")
    if rel and not Path(rel).is_absolute() and ".." not in Path(rel).parts:
        candidates.append(str(Path.home() / rel))
    candidates.append(str(_mirror_path(ident)))
    for candidate in candidates:
        if os.path.isdir(candidate) and _same_repo(identity(candidate), ident):
            return _main_checkout(candidate) or os.path.realpath(candidate)
    return None


def _mirror_path(ident: dict) -> Path:
    url = (ident.get("remotes") or {}).get(ident.get("upstream_remote"))
    if not url:
        url = next(iter((ident.get("remotes") or {}).values()), "")
    bits = [util.safe_name(p, fallback="repo") for p in url.split("/") if p]
    if len(bits) >= 3 and not url.startswith("/"):
        host, owner, name = bits[0], "-".join(bits[1:-1]), bits[-1]
    else:
        host, owner = "local", "objects"
        name = util.safe_name(ident.get("name", "repo")) + "-" + util.sha256_bytes(
            " ".join(ident.get("roots") or [url]).encode())[:12]
    return paths.mirrors_dir() / host / owner / (name + ".git")


def ensure_mirror(ctx, ident: dict, bundle: str | None = None) -> str:
    target = _mirror_path(ident)
    url = ident.get("url") or (ident.get("urls") or {}).get(ident.get("upstream_remote"))
    with store.locked(store.lock_path(target)):
        if not target.exists():
            target.parent.mkdir(parents=True, exist_ok=True)
            if url and can_reach(url):
                p = _run("", ["clone", "--bare", "--", url, str(target)], timeout=120,
                         env={"GIT_SSH_COMMAND": "ssh -o BatchMode=yes"})
                if not p.ok:
                    raise errors.internal("could not clone repo mirror", details={"stderr": p.err})
            else:
                out("", "init", "--bare", str(target))
                if url:
                    out(str(target), "remote", "add", "origin", url)
        elif _try(str(target), "rev-parse", "--is-bare-repository") != "true":
            raise errors.refused("mirror path is taken", "already_exists")
        if bundle:
            out(str(target), "bundle", "verify", os.path.abspath(bundle))
            out(str(target), "fetch", os.path.abspath(bundle), "HEAD")
        register(str(target))
    return str(target)


def can_reach(url: str) -> bool:
    if not url:
        return False
    hit = _reach.get(url)
    if hit and util.monotonic() - hit[0] < 600:
        return hit[1]
    p = _run("", ["ls-remote", "--exit-code", "--", url, "HEAD"], timeout=15,
             env={"GIT_SSH_COMMAND": "ssh -o BatchMode=yes"})
    result = p.ok
    _reach[url] = (util.monotonic(), result)
    return result


def branch_holder(repo: str, branch: str) -> str | None:
    # -z avoids git's quoting of newline and non-ASCII worktree paths.
    p = git(repo, "worktree", "list", "--porcelain", "-z")
    current = None
    for token in p.out.split("\0"):
        if token.startswith("worktree "):
            current = token[9:]
        elif token == "branch refs/heads/" + branch:
            return current
    return None


def _trust_file() -> Path:
    return paths.state_dir() / "repo-trust.json"


def trusted(root: str) -> bool:
    root = _toplevel(root) or os.path.realpath(root)
    record = next((r for r in trust_list() if r.get("path") == root), None)
    return bool(record and _same_repo(record["identity"], identity(root)))


def trust(root: str) -> dict:
    root = _toplevel(root) or os.path.realpath(root)
    ident = identity(root)
    if not ident.get("roots"):
        raise errors.refused("trust requires a committed git repo", "requirement_missing")
    record = {"path": os.path.realpath(root), "identity": ident, "trusted_at": util.now()}
    def add(doc):
        doc["repos"] = [r for r in doc.get("repos", []) if r.get("path") != record["path"]] + [record]
    store.update_json(_trust_file(), add)
    return record


def untrust(root: str) -> bool:
    removed = []
    root = _toplevel(root) or os.path.realpath(root)
    def drop(doc):
        rows = doc.get("repos", [])
        removed.extend(r for r in rows if r.get("path") == root)
        doc["repos"] = [r for r in rows if r.get("path") != root]
    store.update_json(_trust_file(), drop)
    return bool(removed)


def trust_list() -> list[dict]:
    return store.read_json(_trust_file(), {}).get("repos", [])


def _owned(path: str) -> dict | None:
    return store.read_json(paths.repos_index(), {}).get("worktrees", {}).get(os.path.realpath(path))


def _record_owned(path: str, unit: str, repo: str, branch_created: str | None = None) -> None:
    def add(doc):
        doc.setdefault("worktrees", {})[os.path.realpath(path)] = {
            "unit": unit, "repo": repo, "branch_created": branch_created}
    store.update_json(paths.repos_index(), add)
    register(path)
    def journal(doc):
        entry = {"kind": "worktree", "path": os.path.realpath(path), "repo": repo,
                 "unit": unit, "branch_created": branch_created, "written_at": util.now()}
        rows = doc.setdefault("outside", [])
        if not any(r.get("kind") == "worktree" and r.get("path") == entry["path"] for r in rows):
            rows.append(entry)
        if branch_created and branch_created.startswith("airship/"):
            ref = {"kind": "git_ref", "repo": repo, "ref": "refs/heads/" + branch_created,
                   "head": _try(repo, "rev-parse", "refs/heads/" + branch_created)}
            if ref not in rows:
                rows.append(ref)
    store.update_json(paths.install_file(), journal)


def _forget_owned(path: str) -> None:
    def drop(doc):
        doc.get("worktrees", {}).pop(os.path.realpath(path), None)
        for row in doc.get("repos", []):
            row["paths"] = [p for p in row.get("paths", []) if p != os.path.realpath(path)]
    store.update_json(paths.repos_index(), drop)
