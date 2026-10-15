"""git helpers; every call runs with GIT_TERMINAL_PROMPT=0 and never prompts.

Calls also run with GIT_OPTIONAL_LOCKS=0 so reads (status, diff) never take the index lock:
a move's export must only read the source checkout (moves.md §7.2).
"""

from __future__ import annotations

import os
from pathlib import Path
import shutil
import tempfile

from .. import errors, util
from ..util import Proc


_ENV = {
    "GIT_TERMINAL_PROMPT": "0",
    "GIT_OPTIONAL_LOCKS": "0",
    "GIT_ASKPASS": "true",
    "SSH_ASKPASS": "true",
    "GCM_INTERACTIVE": "never",
    "GIT_EDITOR": "true",
    "GIT_MERGE_AUTOEDIT": "no",
}


def _env(extra: dict | None = None) -> dict:
    env = dict(os.environ)
    env.update(_ENV)
    env.update(extra or {})
    return env


def git(root: str, *args: str, input: str | bytes | None = None, timeout: float | None = 60) -> Proc:
    """Run git in `root` (no `-C` when `root` is empty)."""
    return _run(root, args, input=input, timeout=timeout)


def _run(root: str, args, *, input=None, timeout: float | None = 60, env: dict | None = None) -> Proc:
    argv = ["git"] + (["-C", str(root)] if root else []) + [str(a) for a in args]
    return util.run(argv, input=input, timeout=timeout, env=_env(env))


def out(root: str, *args: str) -> str:
    """stdout of a git command (stripped); raises on failure."""
    p = git(root, *args)
    if not p.ok:
        raise _failed(args, p)
    return p.out.strip()


def z(root: str, *args: str) -> list[str]:
    """NUL-split stdout of a `-z` git command."""
    p = git(root, *args)
    if not p.ok:
        raise _failed(args, p)
    return [x for x in p.out.split("\0") if x]


def _failed(args, p: Proc) -> errors.AirshipError:
    what = " ".join(str(a) for a in args[:3])
    return errors.internal(f"git {what} failed: {util.one_line(p.err or p.out, 300) or f'exit {p.rc}'}",
                           details={"argv": ["git", *[str(a) for a in args]], "rc": p.rc})


def _try(root: str, *args: str) -> str:
    """stdout (stripped) or '' on failure; for probes."""
    p = git(root, *args)
    return p.out.strip() if p.ok else ""


def _toplevel(path: str) -> str:
    """Realpath of the work tree containing `path`, or '' when it is not in one."""
    if not path or not os.path.isdir(path):
        return ""
    top = _try(path, "rev-parse", "--show-toplevel")
    return os.path.realpath(top) if top else ""


def _common_dir(root: str) -> str:
    """Absolute git common dir (shared by every linked worktree)."""
    d = _try(root, "rev-parse", "--path-format=absolute", "--git-common-dir")
    return os.path.realpath(d) if d else ""


def _git_dir(root: str) -> str:
    d = _try(root, "rev-parse", "--path-format=absolute", "--git-dir")
    return os.path.realpath(d) if d else ""


def _main_checkout(root: str) -> str:
    """The repo that owns `root`'s objects: the main work tree, or the bare repo itself."""
    common = _common_dir(root)
    if not common:
        return ""
    if _try(common, "rev-parse", "--is-bare-repository") == "true":
        return common
    return os.path.dirname(common) if os.path.basename(common) == ".git" else common


def _has_commit(root: str, sha: str) -> bool:
    return bool(sha) and git(root, "cat-file", "-e", f"{sha}^{{commit}}").ok


def _index_tree(root: str) -> str:
    directory = _git_dir(root)
    index = Path(directory) / "index" if directory else None
    if index is None or not index.is_file():
        return ""
    # write-tree updates cache-tree metadata even with optional locks disabled.
    with tempfile.TemporaryDirectory(prefix="airship-index-") as tmp:
        target = Path(tmp) / "index"
        shutil.copyfile(index, target)
        p = _run(root, ["write-tree"], env={"GIT_INDEX_FILE": str(target)})
        if not p.ok:
            raise _failed(["write-tree"], p)
        return p.out.strip()
