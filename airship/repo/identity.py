"""Repo identity: root commits, normalized remotes, default branch (moves.md §8.1)."""

from __future__ import annotations

import functools
import os
import re

from .. import util
from .git import _main_checkout, _toplevel, _try, git


_SCHEME = re.compile(r"^[A-Za-z][A-Za-z0-9+.-]*://")
_SCP = re.compile(r"^(?:(?P<user>[^@/]+)@)?(?P<host>[^:/]+):(?P<path>(?!//).*)$")


def identity(root: str) -> dict:
    """{roots[], remotes{}, upstream_remote, default_branch, name}.

    Also carries `urls{}` (raw remote URLs), `url` (the upstream remote's raw URL) and `root`
    (the work tree's realpath) so a destination can clone or match it."""
    top = _toplevel(root) or (os.path.realpath(root) if root else "")
    if not top:
        top = os.path.realpath(root) if root and os.path.isdir(root) else ""
    roots = sorted(_try(top, "rev-list", "--max-parents=0", "HEAD").split())[:3] if top else []
    urls = _remote_urls(top) if top else {}
    remotes = {name: normalize_url(u) for name, u in urls.items()}
    upstream = _upstream_remote(top, urls) if top else None
    norm = remotes.get(upstream) if upstream else None
    name = os.path.basename(norm) if norm else os.path.basename(_main_checkout(top) or top or "")
    if name.endswith(".git"):
        name = name[:-4]
    return {"roots": roots, "remotes": remotes, "urls": urls, "upstream_remote": upstream,
            "url": urls.get(upstream) if upstream else None,
            "default_branch": default_branch(top) if top else None,
            "name": util.safe_name(name, fallback="repo"), "root": top}


def normalize_url(url: str) -> str:
    """`git@github.com:you/app.git` and `https://github.com/you/app` → `github.com/you/app`."""
    u = (url or "").strip()
    if not u:
        return ""
    host = path = ""
    ssh = False
    if u.startswith("file://"):
        return _strip(os.path.normpath(u[len("file://"):] or "/"))
    if _SCHEME.match(u):
        scheme, rest = u.split("://", 1)
        ssh = scheme.lower() in ("ssh", "git+ssh", "ssh+git")
        netloc, _, path = rest.partition("/")
        host = netloc.rsplit("@", 1)[-1]
        if host.startswith("["):
            host = host.split("]", 1)[0].lstrip("[")
        else:
            host = host.split(":", 1)[0]
    elif u.startswith(("/", ".", "~")) or (os.sep in u and ":" not in u.split(os.sep, 1)[0]):
        return _strip(os.path.normpath(os.path.expanduser(u)))
    else:
        m = _SCP.match(u)
        if not m:
            return _strip(u)
        host, path, ssh = m.group("host"), m.group("path"), True
    if ssh:
        host = _ssh_hostname(host)
    host = host.lower()
    path = path.lstrip("/")
    if path.startswith("~"):
        path = path.lstrip("~").lstrip("/")
    return _strip(f"{host}/{path}" if path else host)


def default_branch(repo: str) -> str | None:
    """From `refs/remotes/<r>/HEAD`; never a literal guess."""
    if not repo:
        return None
    urls = _remote_urls(repo)
    order = []
    up = _upstream_remote(repo, urls)
    if up:
        order.append(up)
    order += [r for r in sorted(urls) if r not in order]
    for r in order:
        ref = _try(repo, "symbolic-ref", "-q", f"refs/remotes/{r}/HEAD")
        prefix = f"refs/remotes/{r}/"
        if ref.startswith(prefix):
            return ref[len(prefix):]
    return None


def _strip(s: str) -> str:
    s = s.rstrip("/")
    if s.endswith(".git"):
        s = s[:-4]
    return s.rstrip("/")


@functools.lru_cache(maxsize=64)
def _ssh_hostname(alias: str) -> str:
    """Resolve an ssh alias with `ssh -G` (reads config only; never connects)."""
    p = util.run(["ssh", "-G", alias], timeout=5)
    if p.ok:
        for line in p.out.splitlines():
            k, _, v = line.partition(" ")
            if k.lower() == "hostname" and v.strip():
                return v.strip()
    return alias


def _remote_urls(repo: str) -> dict[str, str]:
    p = git(repo, "config", "--get-regexp", r"^remote\..*\.url$")
    out: dict[str, str] = {}
    if p.ok:
        for line in p.out.splitlines():
            key, _, val = line.partition(" ")
            name = key[len("remote."):-len(".url")]
            if name and val:
                out[name] = val.strip()
    return out


def _upstream_remote(repo: str, urls: dict[str, str]) -> str | None:
    """The current branch's upstream remote; else the remote with a HEAD symref; else the only one."""
    if not urls:
        return None
    branch = _try(repo, "symbolic-ref", "-q", "--short", "HEAD")
    if branch:
        r = _try(repo, "config", f"branch.{branch}.remote")
        if r in urls:
            return r
    for r in sorted(urls):
        if git(repo, "symbolic-ref", "-q", f"refs/remotes/{r}/HEAD").ok:
            return r
    return sorted(urls)[0]


def _same_repo(a: dict, b: dict) -> bool:
    """Two identities name the same project: a shared normalized remote, else a shared root commit
    (a fork or a clone without remotes)."""
    ra, rb = set((a.get("remotes") or {}).values()) - {""}, set((b.get("remotes") or {}).values()) - {""}
    if ra & rb:
        return True
    return bool(set(a.get("roots") or []) & set(b.get("roots") or []))
