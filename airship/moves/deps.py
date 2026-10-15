"""Frozen dependency jobs, selected by tracked lockfiles and source dependency dirs."""
from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
import fnmatch
import math
import os
from pathlib import Path
import re
import shlex
import shutil
import tempfile
from typing import TYPE_CHECKING

from .. import errors, util
from ..host import platform
from ..repo import checkout
from ..repo.git import _try, z

if TYPE_CHECKING:
    import argparse
    from ..context import Ctx

DETECTORS: tuple = (
    ("pnpm-lock.yaml", ("node_modules",), ("pnpm", "install", "--frozen-lockfile")),
    ("package-lock.json", ("node_modules",), ("npm", "ci")),
    ("yarn.lock", ("node_modules", ".yarn/install-state.gz"), ("yarn", "install", "--frozen-lockfile")),
    ("bun.lock*", ("node_modules",), ("bun", "install", "--frozen-lockfile")),
    ("uv.lock", (".venv",), ("uv", "sync", "--frozen")),
    ("poetry.lock", (".venv",), ("poetry", "install", "--no-interaction", "--sync")),
    ("Pipfile.lock", (".venv",), ("pipenv", "sync")),
    ("requirements*.txt", (".venv/pyvenv.cfg",), ("python",)),
    ("Gemfile.lock", ("vendor/bundle", ".bundle/config"), ("bundle", "install")),
    ("composer.lock", ("vendor",), ("composer", "install", "--no-interaction")),
    ("mix.lock", ("deps",), ("mix", "deps.get")),
    ("pubspec.lock", (".dart_tool",), ("dart", "pub", "get")),
)


def _detect(root: str, mirror: bool) -> list[dict]:
    jobs, seen = [], set()
    if _try(root, "rev-parse", "--show-toplevel"):
        files = z(root, "ls-files", "-z")
    else:
        from .carry import SKIP
        files = []
        for top, dirs, names in os.walk(root):
            dirs[:] = [d for d in dirs if d not in SKIP and d != ".git" and not (Path(top) / d).is_symlink()]
            files.extend(os.path.relpath(Path(top) / name, root) for name in names)
            if len(files) > 50000:
                break
    for rel in files:
        p = Path(root) / rel
        for pattern, dirs, command in DETECTORS:
            if not fnmatch.fnmatch(p.name, pattern):
                continue
            if pattern == "bun.lock*" and p.name not in ("bun.lock", "bun.lockb"):
                continue
            if mirror and not any((p.parent / d).exists() for d in dirs):
                continue
            argv = list(command)
            shell = None
            if p.name == "yarn.lock":
                berry = (p.parent / ".yarnrc.yml").exists() or "__metadata:" in p.read_text(errors="replace")
                if berry:
                    argv[-1] = "--immutable"
            if p.name == "uv.lock":
                config = p.parent / "pyproject.toml"
                if config.exists() and re.search(r"\[tool\.uv\.workspace\]", config.read_text()):
                    argv += ["--all-packages"]
            if p.name.startswith("requirements"):
                cfg = p.parent / ".venv" / "pyvenv.cfg"
                pin = cfg.read_text() if cfg.exists() else ""
                version = re.search(r"(?:version|version_info)\s*=\s*(\d+\.\d+)", pin)
                py = "python" + version[1] if version else "python3"
                shell = shlex.join([py, "-m", "venv", ".venv"]) + " && " + shlex.join([".venv/bin/pip", "install", "-r", p.name])
                argv = [py, "-m", "venv", ".venv"]
            if p.name == "pubspec.lock" and (p.parent / "pubspec.yaml").exists():
                if re.search(r"sdk:\s*flutter", (p.parent / "pubspec.yaml").read_text()):
                    argv[0] = "flutter"
            directory = os.path.relpath(p.parent, root)
            key = (directory, tuple(argv), shell)
            if key in seen:
                continue
            seen.add(key)
            job = {"id": rel, "dir": directory, "argv": argv}
            if shell:
                job["shell"] = shell
            jobs.append(job)
    return jobs


def detect(root: str) -> list[dict]:
    return _detect(root, True)


def _base(root: str) -> str:
    from ..repo.identity import default_branch, identity
    upstream = _try(root, "rev-parse", "--abbrev-ref", "@{upstream}")
    if not upstream:
        ident = identity(root)
        branch = default_branch(root)
        if branch and ident.get("upstream_remote"):
            upstream = "refs/remotes/" + ident["upstream_remote"] + "/" + branch
    return (_try(root, "merge-base", "HEAD", upstream) if upstream else "") or "HEAD"


def _repo_config(root: str) -> dict:
    import json
    text = _try(root, "show", f"{_base(root)}:.airship/move.json")
    try:
        cfg = json.loads(text) if text else {}
    except ValueError:
        raise errors.refused("invalid repo move configuration", "preflight_failed")
    if not isinstance(cfg, dict):
        raise errors.refused("repo move configuration must be an object", "preflight_failed")
    for key in ("carry", "skip"):
        if key in cfg and (not isinstance(cfg[key], list) or any(not isinstance(v, str) for v in cfg[key])):
            raise errors.refused(f"repo move {key} must be a list of globs", "preflight_failed")
    if "blockers" in cfg and (not isinstance(cfg["blockers"], list) or any(not isinstance(v, dict) for v in cfg["blockers"])):
        raise errors.refused("repo move blockers must be a list of objects", "preflight_failed")
    for key in ("max_carry_mb", "max_file_mb"):
        if key in cfg and (type(cfg[key]) not in (int, float) or not math.isfinite(cfg[key]) or cfg[key] < 0):
            raise errors.refused(f"repo move {key} must be a finite nonnegative number", "preflight_failed")
    if "carry_ignored" in cfg and not isinstance(cfg["carry_ignored"], bool):
        raise errors.refused("repo move carry_ignored must be a boolean", "preflight_failed")
    return cfg


def _repo_jobs(root: str) -> list[dict] | None:
    cfg = _repo_config(root)
    if cfg.get("rehydrate") is not None:
        entries = cfg["rehydrate"]
        if not isinstance(entries, list) or any(not isinstance(argv, list) or not argv or
                not all(isinstance(s, str) for s in argv) for argv in entries):
            raise errors.refused("repo rehydrate entries must be argv lists", "preflight_failed")
        return [{"id": f"repo-{n}", "dir": ".", "argv": argv} for n, argv in enumerate(entries)]
    # Executable content comes from base, never the mutable working tree.
    code = _try(root, "show", f"{_base(root)}:.airship/rehydrate")
    if code and checkout.trusted(root):
        return [{"id": "repo-rehydrate", "dir": ".", "argv": [], "script": code, "requires_repo_trust": True}]
    return None


def plan(root: str, framework_jobs: list[dict], mode: str = "extend") -> list[dict]:
    if mode not in ("extend", "replace", "off"):
        raise errors.usage("invalid rehydrate mode", "invalid_value")
    repo = _repo_jobs(root)
    if repo is not None:
        jobs = repo
    elif mode == "off":
        return []
    else:
        jobs = ([] if mode == "replace" else detect(root)) + list(framework_jobs)
    return _host_jobs(root, jobs)


def _host_jobs(root: str, jobs: list[dict]) -> list[dict]:
    first = []
    if (Path(root) / "mise.toml").exists():
        first.append({"id": "toolchain", "dir": ".", "argv": ["mise", "install"], "optional": True})
    elif (Path(root) / ".tool-versions").exists():
        first.append({"id": "toolchain", "dir": ".", "argv": ["asdf", "install"], "optional": True})
    envrc = Path(root) / ".envrc"
    if envrc.is_file() and shutil.which("direnv"):
        import json
        p = util.run(["direnv", "status", "--json"], cwd=root, timeout=10)
        try:
            status = json.loads(p.out) if p.ok else {}
        except ValueError:
            status = {}
        rc = status.get("loadedRC") or status.get("foundRC") or {}
        if rc.get("allowed") == 0 and os.path.realpath(rc.get("path", "")) == str(envrc.resolve()):
            first.append({"id": "direnv-allow", "dir": ".", "argv": ["direnv", "allow"],
                          "envrc_sha256": util.sha256_file(envrc)})
            jobs = [{**j, "direnv": True} for j in jobs]
    return first + jobs


def run(jobs: list[dict], root: str, *, timeout: float = 900) -> list[dict]:
    def one(job):
        script_path = None
        cmd = ""
        try:
            env = {**os.environ, **{str(k): str(v) for k, v in job.get("env", {}).items()}}
            cwd = os.path.realpath(os.path.join(root, job.get("dir", ".")))
            if os.path.commonpath([os.path.realpath(root), cwd]) != os.path.realpath(root):
                return {"id": job["id"], "cmd": "", "ok": False, "last_line": "job directory is outside the workspace"}
            if job.get("requires_repo_trust") and not checkout.trusted(root):
                return {"id": job["id"], "cmd": job["id"], "ok": False,
                        "last_line": "repo executable skipped: this repo is not trusted on this host"}
            argv = list(job.get("argv") or [])
            cmd = job.get("shell") or shlex.join(argv)
            if argv and argv[0] in ("pnpm", "yarn"):
                # Probe in the same login shell as the install, not the controller's PATH.
                tool = util.run(platform.shell_command("command -v " + shlex.quote(argv[0])), timeout=10, env=env, cwd=cwd)
                if not tool.ok:
                    cmd = "corepack " + cmd
            if job.get("script"):
                script = job["script"]
                # Respect a script's shebang even though it came from the trusted base tree.
                if script.startswith("#!"):
                    interpreter = shlex.split(script.splitlines()[0][2:])
                    with tempfile.NamedTemporaryFile(mode="w", prefix="airship-rehydrate-", delete=False) as fh:
                        script_path = fh.name
                        fh.write(script)
                    cmd = shlex.join(interpreter + [script_path])
                else:
                    cmd = script
            if job.get("envrc_sha256"):
                file = Path(root) / ".envrc"
                if not file.exists() or util.sha256_file(file) != job["envrc_sha256"]:
                    return {"id": job["id"], "cmd": cmd, "ok": False, "last_line": ".envrc differs from the allowed source content"}
            if job.get("direnv"):
                cmd = shlex.join(["direnv", "exec", root, *platform.shell_command(cmd, login=False)])
            if job.get("optional") and argv:
                found = util.run(platform.shell_command("command -v " + shlex.quote(argv[0])), timeout=10, env=env, cwd=cwd)
                if not found.ok:
                    return {"id": job["id"], "cmd": cmd, "ok": True, "last_line": "optional toolchain manager is unavailable"}
            p = util.run(platform.shell_command(cmd), cwd=cwd, timeout=timeout, env=env)
            lines = [s for s in (p.err or p.out).splitlines() if s.strip()]
            return {"id": job["id"], "cmd": cmd, "ok": p.ok,
                    "last_line": util.one_line(lines[-1], 160) if lines else ("" if p.ok else f"exit {p.rc}")}
        except (OSError, ValueError, TypeError, errors.AirshipError) as e:
            return {"id": job["id"], "cmd": cmd, "ok": False, "last_line": util.one_line(str(e), 160)}
        finally:
            if script_path:
                Path(script_path).unlink(missing_ok=True)
    first = [j for j in jobs if j.get("id") in ("toolchain", "direnv-allow")]
    rest = [j for j in jobs if j not in first]
    results = [one(j) for j in first]
    with ThreadPoolExecutor(max_workers=2) as pool:
        return results + list(pool.map(one, rest))


def cmd__rehydrate(ctx: Ctx, a: argparse.Namespace) -> dict:
    root = os.path.realpath(a.dir)
    jobs = _repo_jobs(root)
    if jobs is None:
        jobs = _detect(root, False)
    results = run(_host_jobs(root, jobs), root)
    return {"jobs": results, "ok": all(j["ok"] for j in results)}
