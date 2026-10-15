"""Read-only workspace export, verified landing and guarded cleanup."""
from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import stat
import tempfile

from .. import errors, paths, store, util
from ..host import procs
from ..repo import checkout, worktree
from ..repo.git import _git_dir, _has_commit, _index_tree, _main_checkout, _run, _toplevel, _try, git, out, z
from ..repo.identity import default_branch, identity
from . import carry, deps
from .prompt import map_path

MODES = ("git-owned", "git-sole", "git-shared", "dir", "none")


def _journal_ref(repo, ref, head):
    if not ref.startswith("refs/airship/"):
        return
    def record(doc):
        entry = {"kind": "git_ref", "repo": repo, "ref": ref, "head": head,
                 "written_at": util.now()}
        rows = doc.setdefault("outside", [])
        if not any(r.get("repo") == repo and r.get("ref") == ref for r in rows):
            rows.append(entry)
    store.update_json(paths.install_file(), record)


def _inside(path: str, root: str) -> bool:
    return os.path.commonpath([os.path.realpath(path), os.path.realpath(root)]) == os.path.realpath(root)


def classify(path: str, unit: dict) -> str:
    root = _toplevel(path)
    if root:
        owned = checkout._owned(root)
        if unit.get("owns_worktree") and owned and owned.get("unit") == unit.get("name"):
            return "git-owned"
        others = list(unit.get("other_cwds") or [])
        if "other_cwds" not in unit:
            table = procs.proc_table()
            own = {p["pid"] for p in procs.proc_tree(int(unit.get("pid") or unit.get("pane_pid") or 0), table)}
            protected = {os.getpid(), *procs.ancestors(os.getpid(), table)}
            pids = [p["pid"] for p in table if p["pid"] not in own | protected and p.get("uid") == os.getuid()]
            others = list(procs.proc_cwds(pids).values())
        return "git-shared" if any(_inside(p, root) for p in others) else "git-sole"
    path = os.path.realpath(path)
    home = str(Path.home().resolve())
    if _inside(home, path) or not os.path.isdir(path):
        return "none"
    count = 0
    for _, _, files in os.walk(path, followlinks=False):
        count += len(files)
        if count > 50000:
            return "none"
    return "dir"


def _digest(path: str):
    try:
        info = os.lstat(path)
    except FileNotFoundError:
        return None
    if stat.S_ISLNK(info.st_mode):
        return "link:" + util.sha256_bytes(os.fsencode(os.readlink(path)))
    if stat.S_ISDIR(info.st_mode):
        return f"dir:{stat.S_IMODE(info.st_mode):o}"
    if not stat.S_ISREG(info.st_mode):
        raise errors.refused("workspace contains a special file", "preflight_failed")
    return f"sha256:{util.sha256_file(path)}:{stat.S_IMODE(info.st_mode):o}"


def _index_bits(root: str) -> dict:
    flags = {"intent_to_add": [], "skip_worktree": [], "assume_unchanged": []}
    empty = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"
    empty_paths = {record.split("\t", 1)[1] for record in z(root, "ls-files", "--stage", "-z")
                   if empty in record.split("\t", 1)[0]}
    for record in z(root, "ls-files", "-v", "-z"):
        flag, rel = record[0], record[2:]
        if flag.upper() == "S":
            flags["skip_worktree"].append(rel)
        if flag.islower():
            flags["assume_unchanged"].append(rel)
        if rel in empty_paths:
            debug = _try(root, "ls-files", "--debug", "--", rel)
            import re
            found = re.search(r"flags: ([0-9a-fA-F]+)", debug)
            if found and int(found[1], 16) & 0x20000000:
                flags["intent_to_add"].append(rel)
    return flags


def _stale_lock(root: str, stopped: int | float) -> None:
    lock = Path(_git_dir(root)) / "index.lock"
    if not lock.exists():
        return
    table = procs.proc_table()
    holders = procs.open_files([p["pid"] for p in table], str(lock))
    if lock.stat().st_mtime < stopped and not holders:
        lock.unlink()
        util.log("removed a stale git index lock after the source stopped")
    else:
        raise errors.not_ready("git index is locked", "blocked_wait")


def _patch(root: str, cached: bool, selected: list[str] | None) -> str:
    args = ["diff", "--binary", "--full-index", "--no-renames", "--no-color", "--no-ext-diff", "--no-textconv"]
    if cached:
        args += ["--cached", "HEAD"]
    args += ["--"]
    if selected is not None:
        if not selected:
            return ""
        args += selected
    p = git(root, *args)
    if not p.ok:
        raise errors.internal("workspace diff failed", details={"stderr": p.err})
    return p.out


def _tree_for_patch(root: str, patch: str) -> str:
    with tempfile.TemporaryDirectory() as tmp:
        env = {"GIT_INDEX_FILE": str(Path(tmp) / "index")}
        p = _run(root, ["read-tree", "HEAD"], env=env)
        if not p.ok:
            raise errors.internal("cannot build snapshot index")
        if patch:
            p = _run(root, ["apply", "--cached", "--whitespace=nowarn", "-"], env=env, input=patch)
            if not p.ok:
                raise errors.internal("cannot build shared snapshot index", details={"stderr": p.err})
        p = _run(root, ["write-tree"], env=env)
        if not p.ok:
            raise errors.internal("cannot write snapshot index")
        return p.out.strip()


def _settings(ctx, root: str, opts: dict) -> dict:
    raw = getattr(ctx.cfg, "raw", ctx.cfg) or {}
    settings = {**raw.get("moves", {}), **raw.get("hosts", {}).get(ctx.host_id, {}).get("moves", {})}
    fw = ctx.fw if ctx.has("fw") or "fw" in getattr(ctx, "_loaders", {}) else None
    overlay = deps._repo_config(root) if _toplevel(root) else {}
    for key in ("carry", "skip", "blockers"):
        requested = opts.get(key)
        if not isinstance(requested, list):
            requested = []
        settings[key] = list(getattr(fw.move, key, []) if fw else []) + list(overlay.get(key, [])) + requested
    if fw:
        if fw.move.max_carry_mb is not None:
            settings["max_carry_mb"] = fw.move.max_carry_mb
        settings["framework_jobs"] = fw.move.rehydrate.get("jobs", [])
        settings["rehydrate_mode"] = fw.move.rehydrate.get("mode", "extend")
    for key in ("max_carry_mb", "max_file_mb", "carry_ignored"):
        if key in overlay:
            settings[key] = overlay[key]
    settings.update({k: v for k, v in opts.items() if k not in ("carry", "skip", "blockers") and v is not None})
    for key in ("max_carry_mb", "warn_carry_mb", "max_file_mb", "max_history_mb", "carry_ignored", "disk_floor_gb"):
        value = os.environ.get("AIRSHIP_MOVE_" + key.upper())
        if value is not None:
            try:
                settings[key] = json.loads(value)
            except ValueError:
                raise errors.usage("invalid move environment setting", "invalid_value", details={"key": key})
    return settings


def snapshot(ctx, unit: dict, out_dir: str) -> dict:
    opts = unit.get("move_opts") or unit.get("opts") or {}
    cwd = os.path.realpath(unit.get("cwd") or unit.get("dir") or str(Path.home()))
    mode = classify(cwd, unit)
    root = _toplevel(cwd) or cwd
    if mode != "none" and (_inside(str(paths.home()), root) or _inside(out_dir, root)):
        raise errors.refused("move storage is inside the source workspace", "preflight_failed",
                             hint="put AIRSHIP_HOME and the bundle outside the workspace before moving")
    opts = _settings(ctx, root, opts)
    stopped = unit.get("source_stopped_at") or opts.get("source_stopped_at")
    if not stopped:
        raise errors.refused("workspace snapshot requires a confirmed source stop", "preflight_failed")
    target = Path(out_dir)
    target.mkdir(parents=True, exist_ok=True)
    # An incomplete retry must not accidentally include a previous completion marker.
    (target / "manifest.json").unlink(missing_ok=True)
    ws = {"mode": mode, "root": root, "rel": os.path.relpath(cwd, root), "digests": {},
          "symlinks": {}, "left_behind": [], "not_carried": [], "deps": []}
    selected = []
    if mode.startswith("git"):
        _stale_lock(root, stopped)
        ident = identity(root)
        if _inside(root, str(Path.home())):
            ident["home_rel"] = os.path.relpath(root, Path.home())
        ws.update(identity=ident, head=out(root, "rev-parse", "HEAD"),
                  branch=_try(root, "symbolic-ref", "-q", "--short", "HEAD") or None)
        if z(root, "diff", "--name-only", "--diff-filter=U", "-z"):
            raise errors.refused("unmerged paths cannot be snapshotted", "preflight_failed")
        if _operations(root):
            raise errors.refused("git operation in progress", "preflight_failed")
        submodules = []
        omitted_submodules = []
        for record in z(root, "ls-files", "--stage", "-z"):
            if not record.startswith("160000 "):
                continue
            rel = record.split("\t", 1)[1]
            expected_head = record.split()[1]
            actual_head = _try(str(Path(root) / rel), "rev-parse", "HEAD") if (Path(root) / rel / ".git").exists() else ""
            base_entry = _try(root, "ls-tree", "HEAD", "--", rel)
            base_head = base_entry.split()[2] if base_entry.startswith("160000 ") else ""
            dirty = expected_head != base_head or (actual_head and (actual_head != expected_head or _try(str(Path(root) / rel), "status", "--porcelain")))
            if dirty:
                if "git.submodule_dirty" not in (opts.get("leave") or []):
                    raise errors.refused("dirty submodule cannot be carried", "preflight_failed", details={"path": rel})
                ws["left_behind"].append({"path": rel, "why": "dirty submodule"})
                omitted_submodules.append(rel)
            if base_head:
                submodules.append(rel)
        ws["submodules"] = submodules
        ws["lfs"] = "filter=lfs" in _try(root, "show", "HEAD:.gitattributes")
        flags = _index_bits(root)
        cutoff = max(0, (unit.get("started") or 0) - 60) if mode == "git-shared" else 0
        def mine(rel):
            return not cutoff or (os.path.lexists(Path(root) / rel) and os.lstat(Path(root) / rel).st_mtime >= cutoff)
        changed = set(z(root, "diff", "--name-only", "--no-renames", "-z", "HEAD"))
        changed.update(z(root, "diff", "--name-only", "--no-renames", "--cached", "-z", "HEAD"))
        # Explicitly include tracked paths hidden from status by index flags.
        changed.update(flags["skip_worktree"] + flags["assume_unchanged"])
        selected_changed = sorted(p for p in changed if mine(p) and p not in omitted_submodules)
        filtered = bool(cutoff or omitted_submodules)
        staged = _patch(root, True, selected_changed if filtered else None)
        unstaged = _patch(root, False, selected_changed if filtered else None)
        store.write_text(target / "staged.patch", staged)
        store.write_text(target / "unstaged.patch", unstaged)
        ws["index_tree"] = _tree_for_patch(root, staged) if filtered else _index_tree(root)
        ws["index_bits"] = {k: [p for p in v if mine(p)] for k, v in flags.items()}
        ws["tracked"] = selected_changed
        ws["since"] = cutoff
        ignored = carry.select_ignored(root, carry=opts.get("carry", []), skip=opts.get("skip", []),
                                       max_mb=opts.get("max_file_mb", 10)) if opts.get("carry_ignored", True) else {"carry": [], "not_carried": []}
        ws["not_carried"] = ignored["not_carried"]
        ws["left_behind"] += [p for p in ignored["not_carried"] if p["why"] == "over per-file cap"]
        selected = z(root, "ls-files", "--others", "--exclude-standard", "-z") + ignored["carry"]
        nested = [p for p in selected if (Path(root) / p / ".git").exists()]
        if nested and "ws.nested_repo" not in opts.get("leave", []):
            raise errors.refused("untracked nested repos cannot be carried", "preflight_failed", details={"paths": nested})
        ws["left_behind"] += [{"path": p, "why": "nested repo"} for p in nested]
        selected = sorted({p for p in selected if p not in nested and mine(p) and not carry._skipped(root, p, opts.get("skip", []))})
        ws["untracked"] = list(selected)
        for rel in selected_changed + selected:
            if rel not in submodules:
                ws["digests"][rel] = _digest(str(Path(root) / rel))
        # Hidden tracked changes are carried as files; no source index bits are cleared.
        selected += [p for p in flags["skip_worktree"] + flags["assume_unchanged"]
                     if mine(p) and os.path.lexists(Path(root) / p)]
        ws["deps"] = deps.plan(root, opts.get("framework_jobs", []), opts.get("rehydrate_mode", "extend"))
        sparse = _try(root, "config", "--bool", "core.sparseCheckout") == "true"
        if sparse:
            sparsefile = Path(_git_dir(root)) / "info" / "sparse-checkout"
            ws["sparse"] = {"cone": _try(root, "config", "--bool", "core.sparseCheckoutCone") == "true",
                            "patterns": sparsefile.read_text() if sparsefile.exists() else ""}
        upstream = _try(root, "rev-parse", "--symbolic-full-name", "@{upstream}")
        if upstream:
            ws["upstream"] = {"ref": upstream, "head": out(root, "rev-parse", upstream)}
        have = [h for h in opts.get("have", [])[:200] if _has_commit(root, h)]
        refs = ["HEAD"] + ([upstream] if upstream else [])
        if not all(out(root, "rev-parse", ref) in have for ref in refs):
            args = ["bundle", "create", str((target / "commits.bundle").resolve()), *refs]
            if have:
                args += ["--not", *have]
            p = git(root, *args, timeout=300)
            if not p.ok:
                raise errors.internal("git bundle failed", details={"stderr": p.err})
        else:
            (target / "commits.bundle").unlink(missing_ok=True)
    elif mode == "dir":
        ws["deps"] = deps.plan(root, opts.get("framework_jobs", []), opts.get("rehydrate_mode", "extend"))
        for top, dirs, files in os.walk(root, followlinks=False):
            dirs[:] = sorted(d for d in dirs if not carry._skipped(root, os.path.relpath(Path(top) / d, root), opts.get("skip", [])))
            links = [d for d in dirs if (Path(top) / d).is_symlink()]
            for name in dirs:
                rel = os.path.relpath(Path(top) / name, root)
                if name not in links:
                    selected.append(rel)
                    ws["digests"][rel] = _digest(str(Path(root) / rel))
            for name in sorted(files + links):
                rel = os.path.relpath(Path(top) / name, root)
                if not carry._skipped(root, rel, opts.get("skip", [])):
                    selected.append(rel)
                    ws["digests"][rel] = _digest(str(Path(root) / rel))
            dirs[:] = [d for d in dirs if d not in links]
    selected = sorted(set(selected))
    for rel, digest in ws["digests"].items():
        if digest and digest.startswith("link:"):
            ws["symlinks"][rel] = os.readlink(Path(root) / rel)
    selected = [p for p in selected if p not in ws["symlinks"]]
    total = sum(os.lstat(Path(root) / p).st_size for p in ws["digests"] if os.path.lexists(Path(root) / p))
    if total > opts.get("max_carry_mb", 500) * 1e6:
        raise errors.refused("workspace exceeds the carry cap", "preflight_failed")
    ws["carry_mb"] = total / 1e6
    carry.build_tar(root, selected, str(target / "files.tar"))
    ws["digest_at_freeze"] = worktree._digest(root) if mode == "git-owned" else None
    manifest = {"workspace": ws, "unit": unit, "source_stopped_at": stopped,
                "from_env": {"home": str(Path.home())}, "deps": ws["deps"], "sha256": {}}
    for file in sorted(target.iterdir()):
        if file.is_file() and file.name != "manifest.json":
            manifest["sha256"][file.name] = util.sha256_file(file)
    store.write_json(target / "manifest.json", manifest)
    return manifest


def _operations(root: str) -> list[str]:
    d = Path(_git_dir(root))
    return [name for name in ("rebase-merge", "rebase-apply", "MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "BISECT_LOG")
            if (d / name).exists()]


def _ws(manifest: dict) -> dict:
    return manifest.get("workspace", manifest)


def _apply(root: str, patch: Path, index: bool) -> None:
    if not patch.exists() or not patch.stat().st_size:
        return
    if index and git(root, "apply", "--cached", "--reverse", "--check", str(patch.resolve())).ok:
        return
    args = ["apply", "--whitespace=nowarn"] + (["--index"] if index else [])
    p = git(root, *args, "--check", str(patch.resolve()))
    if p.ok:
        out(root, *args, str(patch.resolve()))
    elif not git(root, *args, "--reverse", "--check", str(patch.resolve())).ok:
        raise errors.refused("workspace patch conflicts with destination contents", "preflight_failed", details={"stderr": p.err})


def _landing_branch(repo: str, ws: dict, name: str) -> tuple[str, bool]:
    original = ws.get("branch")
    branch = original
    if not original or original == (ws.get("identity") or {}).get("default_branch") or ws["mode"] == "git-shared":
        branch = "airship/" + name
    head = ws["head"]
    tip = _try(repo, "rev-parse", "--verify", "refs/heads/" + branch)
    if tip and (checkout.branch_holder(repo, branch) or not git(repo, "merge-base", "--is-ancestor", tip, head).ok):
        branch = "airship/" + name + ("/" + original if original else "/detached")
        base, n = branch, 2
        while _try(repo, "rev-parse", "--verify", "refs/heads/" + branch):
            branch = base + "-" + str(n)
            n += 1
        tip = ""
    if not git(repo, "check-ref-format", "--branch", branch).ok:
        raise errors.usage("invalid destination branch", "invalid_value")
    if tip and tip != head:
        # The old value is supplied: concurrent changes lose the CAS, never a forced move.
        out(repo, "update-ref", "refs/heads/" + branch, head, tip)
    return branch, not bool(tip)


def _dir_root(ws: dict, name: str, mapping: dict, created: list) -> str:
    root = map_path(ws["root"], mapping)
    previous = any(c.get("path") == root and c.get("kind") == "dir" for c in created)
    if not _inside(root, str(Path.home())) or (os.path.lexists(root) and not previous):
        return str(paths.workspaces_dir() / name)
    return root


def land(ctx, manifest: dict, bundle_dir: str, dest: dict) -> dict:
    if not manifest.get("source_stopped_at"):
        raise errors.refused("manifest lacks a confirmed source stop", "preflight_failed")
    ws = _ws(manifest)
    rel_cwd = ws.get("rel", ".")
    if rel_cwd != ".":
        carry._safe_rel(rel_cwd)
    for rel, digest in manifest.get("sha256", {}).items():
        carry._safe_rel(rel)
        file = Path(bundle_dir) / rel
        if not file.is_file() or file.is_symlink() or util.sha256_file(file) != digest:
            raise errors.refused("bundle checksum mismatch", "preflight_failed", details={"path": rel})
    unit = manifest.get("unit") or {}
    name = dest.get("name") or unit.get("name")
    paths.unit_dir(name)  # validate before using a unit as a path segment
    created = dest.setdefault("created", [])
    mapping = dict(dest.get("path_map") or {})
    home = manifest.get("from_env", {}).get("home")
    if home:
        mapping[home] = str(Path.home())
    mode = ws["mode"]
    branch = None
    if mode.startswith("git"):
        ident = ws["identity"]
        root = str(paths.worktrees_dir() / util.safe_name(ident.get("name", "repo")) / name)
        mapping[ws["root"]] = root
        if os.path.lexists(root):
            owner = checkout._owned(root)
            intent = next((c for c in created if c.get("path") == root and c.get("kind") == "worktree"), None)
            if not owner and intent and _toplevel(root) == os.path.realpath(root):
                checkout._record_owned(root, name, intent["repo"])
                owner = checkout._owned(root)
            if not owner or owner["unit"] != name:
                raise errors.refused("landing path is taken by something airship did not create", "preflight_failed")
            if not _verify(ws, root, mapping):
                cwd = Path(root) / rel_cwd
                if not _inside(str(cwd), root):
                    raise errors.refused("cwd escapes the workspace", "preflight_failed")
                cwd.mkdir(parents=True, exist_ok=True)
                return {"cwd": str(Path(root) / ws.get("rel", ".")), "root": root,
                        "created": created, "path_map": mapping, "branch": _try(root, "symbolic-ref", "--short", "HEAD"),
                        "ws_digest_prepared": worktree._digest(root)}
            current = next((c for c in created if c.get("path") == root and c.get("kind") == "worktree"), None)
            if current is None:
                if _try(root, "status", "--porcelain"):
                    raise errors.refused("existing owned worktree has edits", "preflight_failed")
                repo = owner["repo"]
                out(repo, "worktree", "remove", root)
                checkout._forget_owned(root)
        repo = checkout.resolve(ctx, ident)
        if not repo:
            mirror = checkout._mirror_path(ident)
            was_present = mirror.exists()
            if not was_present:
                created.append({"kind": "mirror", "path": str(mirror)})
            repo = checkout.ensure_mirror(ctx, ident)
        bundle = Path(bundle_dir) / "commits.bundle"
        if bundle.exists():
            out(repo, "bundle", "verify", str(bundle.resolve()))
            ref = "refs/airship/moves/" + (dest.get("id") or "import-" + name)
            out(repo, "fetch", str(bundle.resolve()), "HEAD:" + ref)
            created.append({"kind": "ref", "repo": repo, "name": ref, "head": ws["head"]})
            _journal_ref(repo, ref, ws["head"])
            up = ws.get("upstream")
            if up and not _has_commit(repo, up["head"]):
                out(repo, "fetch", str(bundle.resolve()), up["ref"])
        if not _has_commit(repo, ws["head"]):
            raise errors.refused("destination lacks the snapshot commit", "preflight_failed")
        if not os.path.exists(root):
            branch, new = _landing_branch(repo, ws, name)
            Path(root).parent.mkdir(parents=True, exist_ok=True)
            args = ["worktree", "add", "--quiet"]
            if ws.get("sparse"):
                args += ["--no-checkout"]
            if new:
                args += ["-b", branch, root, ws["head"]]
            else:
                args += [root, branch]
            if new:
                created.append({"kind": "branch", "repo": repo, "name": branch, "head": ws["head"]})
            created.append({"kind": "worktree", "path": root, "repo": repo})
            checkout._record_owned(root, name, repo, branch if new else None)
            out(repo, *args)
            checkout.register(root)
            sparse = ws.get("sparse")
            if sparse:
                out(root, "sparse-checkout", "init", "--cone" if sparse["cone"] else "--no-cone")
                p = git(root, "sparse-checkout", "set", "--no-cone", "--stdin", input=sparse["patterns"])
                if not p.ok:
                    raise errors.internal("cannot restore sparse checkout", details={"stderr": p.err})
                out(root, "config", "core.sparseCheckoutCone", "true" if sparse["cone"] else "false")
                out(root, "checkout")
        if ws.get("submodules"):
            p = git(root, "submodule", "update", "--init", "--recursive", timeout=300)
            if not p.ok:
                raise errors.refused("submodule initialization failed", "preflight_failed", details={"stderr": p.err})
        if ws.get("lfs"):
            p = git(root, "lfs", "pull", timeout=300)
            if not p.ok:
                raise errors.refused("LFS objects could not be fetched", "preflight_failed", details={"stderr": p.err})
        _apply(root, Path(bundle_dir) / "staged.patch", True)
        _apply(root, Path(bundle_dir) / "unstaged.patch", False)
    elif mode == "dir":
        root = _dir_root(ws, name, mapping, created)
        if os.path.lexists(root) and not any(c.get("path") == root and c.get("kind") == "dir" for c in created):
            raise errors.refused("workspace path is taken", "preflight_failed")
        if not os.path.exists(root):
            if not any(c.get("path") == root and c.get("kind") == "dir" for c in created):
                created.append({"kind": "dir", "path": root})
            Path(root).mkdir(parents=True)
        mapping[ws["root"]] = root
    else:
        cwd = map_path(unit.get("cwd") or ws["root"], mapping)
        root = cwd if os.path.isdir(cwd) else str(Path.home())
        return {"cwd": root, "root": root, "created": created, "path_map": mapping}
    archive = Path(bundle_dir) / "files.tar"
    if archive.exists():
        with tempfile.TemporaryDirectory() as staging:
            entries = carry.extract_tar(str(archive), staging)
            for rel in entries:
                if ".git" in Path(rel).parts:
                    raise errors.refused("archive cannot write git metadata", "preflight_failed")
                dst = Path(root) / rel
                if not _inside(str(dst.parent), root):
                    raise errors.refused("archive path escapes the workspace", "preflight_failed")
                if os.path.lexists(dst) and (mode == "dir" or rel in ws.get("untracked", [])):
                    if _digest(str(dst)) != ws.get("digests", {}).get(rel):
                        raise errors.refused("carried file changed after preparation", "preflight_failed", details={"path": rel})
            for rel in entries:
                src, dst = Path(staging) / rel, Path(root) / rel
                dst.parent.mkdir(parents=True, exist_ok=True)
                if src.is_dir():
                    dst.mkdir(exist_ok=True)
                    os.chmod(dst, int(ws.get("digests", {}).get(rel, "dir:755").split(":")[-1], 8))
                elif src.is_symlink():
                    raise errors.refused("symlinks must be recorded in the manifest", "preflight_failed")
                else:
                    shutil.copy2(src, dst)
    for rel, target in ws.get("symlinks", {}).items():
        carry._safe_rel(rel)
        p = Path(root) / rel
        if any(parent.is_symlink() for parent in p.parents if _inside(str(parent), root)):
            raise errors.refused("symlink path traverses another symlink", "preflight_failed")
        p.parent.mkdir(parents=True, exist_ok=True)
        if os.path.lexists(p):
            if not p.is_symlink():
                raise errors.refused("symlink would replace a regular file", "preflight_failed")
            p.unlink()
        p.symlink_to(carry.remap_symlink(target, mapping))
    if mode.startswith("git"):
        for key, flag in (("intent_to_add", "--intent-to-add"), ("skip_worktree", "--skip-worktree"),
                          ("assume_unchanged", "--assume-unchanged")):
            rels = ws.get("index_bits", {}).get(key, [])
            if rels:
                if key == "intent_to_add":
                    out(root, "add", "-N", "--", *rels)
                else:
                    out(root, "update-index", flag, "--", *rels)
        up = ws.get("upstream")
        if up and _has_commit(repo, up["head"]):
            if not _try(repo, "rev-parse", "--verify", up["ref"]):
                out(repo, "update-ref", up["ref"], up["head"])
                _journal_ref(repo, up["ref"], up["head"])
                created.append({"kind": "ref", "repo": repo, "name": up["ref"], "head": up["head"]})
            if ws.get("branch") and branch == ws["branch"]:
                ident = ws["identity"]
                remote = ident.get("upstream_remote")
                if remote and _try(repo, "config", f"remote.{remote}.url"):
                    out(root, "config", f"branch.{branch}.remote", remote)
                    out(root, "config", f"branch.{branch}.merge", "refs/heads/" + up["ref"].split("/", 3)[-1])
    bad = _verify(ws, root, mapping)
    if bad:
        raise errors.refused("workspace verification failed", "preflight_failed", details={"mismatches": bad})
    rel = ws.get("rel", ".")
    if rel != ".":
        carry._safe_rel(rel)
    cwd = Path(root) / rel
    if not _inside(str(cwd), root):
        raise errors.refused("cwd escapes the workspace", "preflight_failed")
    cwd.mkdir(parents=True, exist_ok=True)
    for item in created:
        if item.get("kind") == "mirror" and os.path.isdir(item["path"]):
            item["digest"] = worktree._digest(item["path"])
    return {"cwd": str(cwd), "root": root, "created": created,
            "path_map": mapping, "branch": branch or _try(root, "symbolic-ref", "--short", "HEAD"),
            "ws_digest_prepared": worktree._digest(root)}


def _verify(ws: dict, root: str, mapping: dict) -> list[str]:
    bad = []
    for rel, expected in ws.get("digests", {}).items():
        carry._safe_rel(rel)
        if rel in ws.get("symlinks", {}):
            expected = "link:" + util.sha256_bytes(os.fsencode(carry.remap_symlink(ws["symlinks"][rel], mapping)))
        if _digest(str(Path(root) / rel)) != expected:
            bad.append(rel + ": content or mode differs")
    if ws.get("mode", "").startswith("git"):
        if _try(root, "rev-parse", "HEAD") != ws["head"]:
            bad.append("HEAD differs")
        if _index_tree(root) != ws["index_tree"]:
            bad.append("index tree differs")
        changed = set(z(root, "diff", "--name-only", "--no-renames", "-z", "HEAD"))
        for rel in sorted(changed - set(ws.get("tracked", [])) - set(ws.get("digests", {}))):
            bad.append(rel + ": unexpected tracked change")
        actual = _index_bits(root)
        for rel in ws.get("submodules", []):
            entry = _try(root, "ls-files", "--stage", "--", rel)
            expected_head = entry.split()[1] if entry.startswith("160000 ") else ""
            sub = Path(root) / rel
            if not (sub / ".git").exists() or _try(str(sub), "rev-parse", "HEAD") != expected_head:
                bad.append(rel + ": submodule HEAD differs")
        for key, flags in ws.get("index_bits", {}).items():
            if sorted(actual[key]) != sorted(flags):
                bad.append(key + " differs")
        sparse = ws.get("sparse")
        if sparse:
            file = Path(_git_dir(root)) / "info" / "sparse-checkout"
            if not file.exists() or file.read_text() != sparse["patterns"]:
                bad.append("sparse patterns differ")
    return bad


def verify(manifest: dict, cwd: str) -> list[str]:
    ws = _ws(manifest)
    root = _toplevel(cwd) if ws.get("mode", "").startswith("git") else cwd
    mapping = {ws["root"]: root}
    if manifest.get("from_env", {}).get("home"):
        mapping[manifest["from_env"]["home"]] = str(Path.home())
    return _verify(ws, root, mapping)


def release(ctx, rec: dict) -> dict:
    manifest = rec.get("manifest") or store.read_json(Path(rec.get("bundle_dir") or paths.move_file(rec["id"], "")) / "manifest.json", {})
    ws = _ws(manifest)
    notes = []
    root = ws.get("root")
    if ws.get("mode") == "git-owned" and root and os.path.isdir(root):
        repo = _main_checkout(root)
        out(repo, "update-ref", "refs/airship/moves/" + rec["id"], ws["head"])
        _journal_ref(repo, "refs/airship/moves/" + rec["id"], ws["head"])
        from .freeze import containers
        if containers({"cwd": root}):
            notes.append("worktree kept: running containers use it")
        elif not worktree.remove_if_unchanged(root, rec.get("ws_digest_at_freeze") or ws.get("digest_at_freeze", "")):
            notes.append("worktree kept: changed since freeze")
        else:
            branch = (rec.get("spec") or {}).get("branch_created")
            if branch is True:
                branch = ws.get("branch")
            if branch and branch != default_branch(repo) and not checkout.branch_holder(repo, branch):
                tip = _try(repo, "rev-parse", "--verify", "refs/heads/" + branch)
                if tip == ws["head"]:
                    out(repo, "update-ref", "-d", "refs/heads/" + branch, tip)
    bundle = Path(rec.get("bundle_dir") or paths.move_file(rec["id"], ""))
    retained = paths.moves_dir() / "retained" / rec["id"]
    if bundle.exists() and bundle != retained and not retained.exists():
        retained.parent.mkdir(parents=True, exist_ok=True)
        os.rename(bundle, retained)
    return {"notes": notes, "retained": str(retained)}


def abort(ctx, rec: dict) -> dict:
    from ..runtimes.base import undo_import
    salvage, removed = [], []
    protected_repos = set()
    expected = rec.get("ws_digest_prepared")
    unchanged_mirrors = {c["path"] for c in rec.get("created", [])
                         if c.get("kind") == "mirror" and c.get("digest") and os.path.isdir(c["path"])
                         and worktree._digest(c["path"]) == c["digest"]}
    for item in sorted(rec.get("created", []), key=lambda c: 0 if c["kind"] in ("worktree", "dir") else 1):
        kind, path = item["kind"], item.get("path")
        if kind in ("worktree", "dir") and path and os.path.exists(path):
            if not expected or worktree._digest(path) != expected:
                safe = path + "-salvage-" + rec["id"]
                if os.path.lexists(safe):
                    safe += "-" + util.sha256_bytes(os.urandom(16))[:8]
                if kind == "worktree":
                    out(item["repo"], "worktree", "move", path, safe)
                    protected_repos.add(item["repo"])
                    checkout._forget_owned(path)
                else:
                    os.rename(path, safe)
                salvage.append(safe)
            elif kind == "worktree":
                if worktree.remove_if_unchanged(path, expected):
                    removed.append(path)
            else:
                shutil.rmtree(path)
                removed.append(path)
        elif kind == "branch":
            repo, branch = item["repo"], item["name"]
            tip = _try(repo, "rev-parse", "--verify", "refs/heads/" + branch)
            if tip == item.get("head") and not checkout.branch_holder(repo, branch):
                out(repo, "update-ref", "-d", "refs/heads/" + branch, tip)
        elif kind == "ref":
            tip = _try(item["repo"], "rev-parse", "--verify", item["name"])
            if tip == item.get("head"):
                out(item["repo"], "update-ref", "-d", item["name"], tip)
        elif kind == "mirror" and path and path not in protected_repos:
            if os.path.isdir(path) and len(_try(path, "worktree", "list", "--porcelain").split("worktree ")) <= 2:
                if path in unchanged_mirrors:
                    shutil.rmtree(path)
                    removed.append(path)
                else:
                    salvage.append(path)
        elif kind == "file" and path and os.path.isfile(path):
            if item.get("digest") and util.path_digest(path) == item["digest"]:
                os.unlink(path)
                undo_import(item)
                removed.append(path)
            else:
                salvage.append(path)
        elif kind == "runtime_edit":
            if undo_import(item):
                removed.append(path)
            else:
                salvage.append(path)
        elif kind == "trust" and path:
            checkout.untrust(path)
    return {"removed": removed, "salvage": salvage}
