"""Reverse recorded installation changes while preserving edited files and user data."""
from __future__ import annotations

import os
import shutil
import subprocess
import time
from pathlib import Path
from typing import TYPE_CHECKING

from .. import errors, inventory, paths, store, transport
from . import _digest, _matches_digest

if TYPE_CHECKING:
    import argparse
    from ..context import Ctx



def _run(argv):
    try:
        return subprocess.run(argv, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, timeout=20)
    except (OSError, subprocess.TimeoutExpired):
        return None


def _git(repo, *argv):
    return _run(["git", "-C", str(repo), *argv])


def _moves():
    from ..moves import records
    active = []
    for side, terminal in (("src", records.SRC_TERMINAL), ("dst", records.DST_TERMINAL)):
        for path in paths.moves_dir().glob(f"*.{side}.json"):
            row = store.read_json(path, {})
            if row and row.get("state") not in terminal:
                active.append(row.get("id") or path.name.split(".")[0])
    for path in paths.moves_dir().glob("*.drive.json"):
        row = store.read_json(path, {})
        if row and not row.get("finished_at") and not row.get("done") and not row.get("result") and row.get("outcome") not in ("moved", "rolled_back", "cancelled"):
            active.append(row.get("id") or path.name.split(".")[0])
    return sorted(set(active))


def _trust(record, dry_run):
    if record.get("previous") is True:
        return False
    p = Path(record["path"]).expanduser()
    if not p.exists():
        return True
    from .. import config
    with store.locked(store.lock_path(p)):
        for _ in range(3):
            before = p.stat().st_mtime_ns
            try:
                data = config._read(p)
            except errors.AirshipError:
                return False
            if not isinstance(data, dict) or not isinstance(data.get("projects", {}), dict):
                return False
            project = data.get("projects", {}).get(record.get("key"), {})
            if not isinstance(project, dict):
                return False
            if project.get("hasTrustDialogAccepted") is not True:
                return False
            project["hasTrustDialogAccepted"] = False
            if p.stat().st_mtime_ns == before:
                if not dry_run:
                    store.write_json(p, data)
                return True
    return False


def _ref(record, dry_run):
    repo, ref = record.get("repo") or record.get("path"), record.get("ref") or record.get("branch")
    if not repo or not ref or not (ref.startswith("refs/airship/") or ref.startswith("refs/heads/airship/") or ref.startswith("airship/")):
        return False
    ref = "refs/heads/" + ref if ref.startswith("airship/") else ref
    current = _git(repo, "rev-parse", "--verify", ref)
    if not current or current.returncode:
        return True
    sha = current.stdout.decode().strip()
    recorded = record.get("sha") or record.get("head")
    if recorded and sha != recorded:
        return False
    refs = _git(repo, "for-each-ref", "--format=%(refname)", "--contains", sha)
    if not refs or refs.returncode:
        return False
    others = [r for r in refs.stdout.decode().splitlines() if r != ref and not r.startswith("refs/airship/")]
    if ref.startswith("refs/heads/"):
        holder = _git(repo, "worktree", "list", "--porcelain")
        if not holder or holder.returncode or f"branch {ref}" in holder.stdout.decode():
            return False
    if not others:
        return False
    result = None if dry_run else _git(repo, "update-ref", "-d", ref, sha)
    return dry_run or bool(result and result.returncode == 0)


def _worktree(path, record, occupied, dry_run):
    p = Path(path)
    if not p.exists():
        return True, "missing"
    if any(Path(cwd).is_relative_to(p) for cwd in occupied):
        return False, "in use"
    status = _git(p, "status", "--porcelain", "--untracked-files=all", "--ignored")
    if not status or status.returncode or status.stdout.strip():
        return False, "dirty"
    extra = _git(p, "rev-list", "HEAD", "--not", "--remotes")
    if not extra or extra.returncode or extra.stdout.strip():
        return False, "unpushed"
    if dry_run:
        return True, "clean"
    removed = _git(record.get("repo", p), "worktree", "remove", str(p))
    return bool(removed and removed.returncode == 0), "git refused removal"


def _reverse(record, dry_run):
    kind = record.get("kind")
    p = Path(record["path"]).expanduser() if record.get("path") else None
    if kind in ("transcript", "session", "session_index", "session_transcript"):
        return False, "user conversation"
    if kind == "claude_trust":
        return _trust(record, dry_run), "trust entry changed or unreadable"
    if kind in ("ref", "branch", "git_ref", "git_branch"):
        return _ref(record, dry_run), "ref changed, checked out or not reachable elsewhere"
    if kind in ("launchd", "systemd", "cron"):
        if kind != "cron" and p and p.exists() and (not record.get("digest") or not _matches_digest(p, record["digest"])):
            return False, "edited"
        if not dry_run:
            from ..host import scheduler
            return scheduler._remove(record), "edited"
        return True, ""
    if not p:
        return False, "unknown ownership record"
    if not p.exists() and not p.is_symlink():
        return True, "missing"
    if kind == "symlink":
        if not p.is_symlink() or os.readlink(p) != str(Path(record.get("target", "")).expanduser()):
            return False, "symlink changed"
        if not dry_run:
            p.unlink()
        return True, ""
    if kind == "ssh_control":
        # Master connections have already been closed by uninstall().
        if not dry_run:
            try:
                p.rmdir()
            except OSError:
                return False, "control directory is not empty"
        return True, ""
    if kind != "skill" and not record.get("digest"):
        return False, "unknown ownership record"
    if not record.get("digest") or not _matches_digest(p, record["digest"]):
        return False, "edited"
    if not dry_run:
        if p.is_dir() and not p.is_symlink():
            shutil.rmtree(p)
        else:
            p.unlink()
        if kind in ("skill", "terminfo"):
            for parent in record.get("created_parents", []):
                directory = Path(parent)
                if directory in p.parents:
                    try:
                        directory.rmdir()
                    except OSError:
                        pass
    return True, ""


def _runtime_owned():
    """Files the runtimes themselves write (also when `doctor` or `runtimes ls` probe them with
    `--version`); uninstall reports them and leaves them alone."""
    home = Path.home()
    claude = Path(os.environ.get("CLAUDE_CONFIG_DIR") or home / ".claude")
    codex = Path(os.environ.get("CODEX_HOME") or home / ".codex")
    return (("claude", (home / ".claude.json", claude)), ("codex", (codex,)))


def uninstall(ctx, keep_data: bool = False, *, stop_units: bool = False) -> dict:
    from ..core import policy, state, units
    from ..host import tmux
    if ctx.caller.managed:
        raise errors.refused("uninstall cannot run inside a unit", "operator_only")
    active = _moves()
    if active:
        raise errors.AirshipError("in_progress", "moves must finish before uninstall", code="move_in_progress", details={"moves": active}, hint="airship move resume <id> or airship move rollback <id>")
    server = tmux.managed(ctx.cfg)
    panes = server.panes()
    all_units = units.list_units()
    rows = {p.unit: p for p in panes if p.unit}
    live = [u for u in all_units if (u.name in rows and not rows[u.name].pane_dead) or state.get(u.name) and state.get(u.name).get("phase") in ("starting", "running", "moving", "refreshing")]
    if live and not stop_units:
        raise errors.refused("live units must be stopped before uninstall", "units_running", details={"units": [u.name for u in live]})
    result = {"removed": [], "kept": [], "stopped_units": [u.name for u in live]}
    entries = store.read_json(paths.install_file(), {}).get("outside", [])
    occupied = [p.cwd for foreign in tmux.watched(ctx.cfg) for p in foreign.panes() if not p.unit and p.cwd]
    worktrees = dict(store.read_json(paths.repos_index(), {}).get("worktrees", {}))
    for record in entries:
        if record.get("kind") == "worktree" and record.get("path"):
            worktrees[record["path"]] = record
    if not ctx.dry_run:
        for unit in live:
            units.stop(ctx, unit.name)
            units.close(ctx, unit.name)
        _run(["tmux", "-S", server.socket_path, "kill-server"])
        for host in inventory.hosts(ctx.cfg):
            if host.id != ctx.cfg.self_id and host.ssh:
                argv = transport.ssh_argv(ctx.cfg, host.id, [])
                _run([*argv[:-2], "-O", "exit", host.ssh])
        entries = store.read_json(paths.install_file(), {}).get("outside", [])
    services = {"launchd", "systemd", "cron"}
    for record in reversed(entries):
        if record.get("kind") not in services:
            continue
        okay, reason = _reverse(record, ctx.dry_run)
        if okay:
            result["removed"].append(record.get("path", record.get("kind")))
        else:
            result["kept"].append({"path": record.get("path"), "reason": reason})
    for path, record in worktrees.items():
        okay, reason = (False, "--keep-data") if keep_data else _worktree(path, record, occupied, ctx.dry_run)
        if okay:
            result["removed"].append(path)
            branch = record.get("branch_created")
            if branch:
                _ref({"repo": record.get("repo"), "ref": branch}, ctx.dry_run)
        else:
            result["kept"].append({"path": path, "reason": reason})
    for record in reversed(entries):
        if record.get("kind") in services | {"worktree"}:
            continue
        okay, reason = _reverse(record, ctx.dry_run)
        if okay:
            result["removed"].append(record.get("path", record.get("kind")))
        else:
            result["kept"].append({"path": record.get("path"), "reason": reason})
    if not ctx.dry_run and any(r.get("kind") == "systemd" for r in entries):
        _run(["systemctl", "--user", "daemon-reload"])
    for runtime, owned in _runtime_owned():
        for p in owned:
            if p.exists() or p.is_symlink():
                result["kept"].append({"path": str(p), "reason": f"owned by {runtime}"})
    if not keep_data:
        # Unregistered directories under worktrees are data too, never silently discard them.
        if paths.worktrees_dir().exists():
            known = {str(Path(k["path"])) for k in result["kept"]}
            for p in paths.worktrees_dir().glob("*/*"):
                if p.is_dir() and str(p) not in known and str(p) not in result["removed"]:
                    result["kept"].append({"path": str(p), "reason": "unregistered workspace"})
        destination = Path.home() / f"airship-kept-{ctx.cfg.self_id}-{int(time.time())}"
        moved_repos = {}
        for index, row in enumerate(list(result["kept"])):
            p = Path(row["path"]).expanduser() if row.get("path") else None
            if p and p.is_relative_to(paths.home()) and p.exists():
                target = destination / f"{index}-{p.name}"
                row["moved_to"] = str(target)
                if not ctx.dry_run:
                    target.parent.mkdir(parents=True, exist_ok=True)
                    repo = worktrees.get(str(p), {}).get("repo")
                    if repo and Path(repo).is_relative_to(paths.home()):
                        if repo not in moved_repos and Path(repo).exists():
                            kept_repo = destination / f"repo-{index}-{Path(repo).name}"
                            shutil.move(repo, str(kept_repo))
                            moved_repos[repo] = str(kept_repo)
                            result["kept"].append({"path": repo, "reason": "metadata for kept worktree", "moved_to": str(kept_repo)})
                        repo = moved_repos.get(repo, repo)
                        _git(repo, "worktree", "repair", str(p))
                    moved = _git(repo, "worktree", "move", str(p), str(target)) if repo else None
                    if not moved or moved.returncode:
                        shutil.move(str(p), str(target))
                        if repo:
                            _git(repo, "worktree", "repair", str(target))
        result["removed"].append(str(paths.home()))
        if not ctx.dry_run and paths.home().exists():
            shutil.rmtree(paths.home())
    else:
        for p in (paths.bin_wrapper().parent, paths.zipapp().parent, paths.run_dir()):
            result["removed"].append(str(p))
            if not ctx.dry_run and p.exists():
                shutil.rmtree(p)
    return result


def cmd_uninstall(ctx: Ctx, a: argparse.Namespace) -> dict:
    if getattr(a, "host", None) != "all":
        return {"hosts": {ctx.cfg.self_id: uninstall(ctx, a.keep_data, stop_units=a.stop_units)}, "unreachable": []}
    results, unreachable = {}, []
    complete = False
    try:
        for host in inventory.hosts(ctx.cfg):
            if host.id == ctx.cfg.self_id:
                continue
            argv = ["uninstall"] + (["--keep-data"] if a.keep_data else []) + (["--stop-units"] if a.stop_units else []) + (["--dry-run"] if ctx.dry_run else [])
            result = transport.call(ctx.cfg, host.id, argv)
            if result.ok:
                results[host.id] = (result.data or {}).get("hosts", {}).get(host.id, result.data)
            elif (result.error or {}).get("kind") == "unreachable":
                unreachable.append(host.id)
            else:
                raise errors.AirshipError.from_json(result.error)
        if unreachable:
            raise errors.AirshipError("partial", "workers remain unreachable; controller retained for retry", data={"hosts": results, "unreachable": unreachable})
        results[ctx.cfg.self_id] = uninstall(ctx, a.keep_data, stop_units=a.stop_units)
        complete = True
    finally:
        # Every failed or interrupted attempt must skip workers whose CLI is now gone.
        if not complete and results and not ctx.dry_run and paths.config_file().exists():
            from .. import config
            with store.locked(store.lock_path(paths.config_file())):
                fresh = config.load()
                for host_id in results:
                    if host_id != fresh.self_id:
                        fresh.raw.get("hosts", {}).pop(host_id, None)
                config.save(fresh)
                ctx.set("cfg", fresh)
    return {"hosts": results, "unreachable": []}
