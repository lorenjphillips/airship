"""Workspace round trips use only temporary repos and isolated state roots."""
from __future__ import annotations

import io
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import patch

from airship import errors, paths, store, util
from airship.config import Config
from airship.context import Ctx
from airship.moves import carry, workspace
from airship.repo import checkout, identity, worktree


class WorkspaceFixture(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="airship-workspace-")
        self.addCleanup(self.tmp.cleanup)
        self.base = Path(self.tmp.name).resolve()
        self.userhome = self.base / "home"
        self.userhome.mkdir()
        self.home_patch = patch("pathlib.Path.home", return_value=self.userhome)
        self.home_patch.start()
        self.addCleanup(self.home_patch.stop)
        self.env = patch.dict(os.environ, {"AIRSHIP_HOME": str(self.base / "state-s"),
                         "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1",
                         "GIT_CONFIG_COUNT": "2", "GIT_CONFIG_KEY_0": "gc.auto", "GIT_CONFIG_VALUE_0": "0",
                         "GIT_CONFIG_KEY_1": "maintenance.auto", "GIT_CONFIG_VALUE_1": "false",
                         "GIT_AUTHOR_NAME": "Test", "GIT_AUTHOR_EMAIL": "test@example.com",
                         "GIT_COMMITTER_NAME": "Test", "GIT_COMMITTER_EMAIL": "test@example.com"})
        self.env.start()
        self.addCleanup(self.env.stop)
        self.ctx = Ctx(cfg=Config(raw={"self": "local", "hosts": {"local": {}}}), host_id="local")
        self.repo = self.userhome / "src" / "app"
        self.repo.mkdir(parents=True)
        self.g("init", "-q", "-b", "trunk")
        self.write("same.txt", "base\n")
        self.write("gone.txt", "delete me\n")
        self.write("binary.bin", b"\0\xff\x01")
        self.write(".gitignore", ".env\nnode_modules/\ncache/\nlarge/\n")
        self.g("add", ".")
        self.g("commit", "-qm", "base")
        self.g("checkout", "-qb", "fix")
        self.bundle = self.base / "bundle"
        self.unit = {"name": "worker", "cwd": str(self.repo), "other_cwds": [],
                     "source_stopped_at": util.now(), "started": util.now(), "move_opts": {}}

    def g(self, *argv, cwd=None):
        return subprocess.run(["git", "-C", str(cwd or self.repo), *argv], check=True,
                              capture_output=True, text=True, stdin=subprocess.DEVNULL).stdout.strip()

    def write(self, rel, value):
        path = self.repo / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(value if isinstance(value, bytes) else value.encode())
        return path

    def snap(self):
        return workspace.snapshot(self.ctx, self.unit, str(self.bundle))

    def land(self, manifest, dest=None):
        os.environ["AIRSHIP_HOME"] = str(self.base / "state-d")
        return workspace.land(self.ctx, manifest, str(self.bundle), dest or {"id": "mv-20300101T010203-worker-abcd"})


class TestWorkspace(WorkspaceFixture):
    def test_staged_unstaged_binary_deletion_modes_and_names(self):
        self.write("local.txt", "unpushed\n")
        self.g("add", "local.txt")
        self.g("commit", "-qm", "local work")
        self.write("same.txt", "staged\n")
        self.g("add", "same.txt")
        self.write("same.txt", "unstaged\n")
        self.write("binary.bin", b"\0\xfe\x02more\xff")
        (self.repo / "gone.txt").unlink()
        script = self.write("script", "#!/bin/sh\ntrue\n")
        script.chmod(0o755)
        for name in ("space name", "line\nbreak", "雪.txt"):
            self.write(name, "carried")
        self.write(".env", "VALUE=synthetic\n")
        self.write("node_modules/skip", "generated")
        self.write("cache/CACHEDIR.TAG", "cache")
        self.write("cache/content", "generated")
        (self.repo / "link").symlink_to("same.txt")
        before = self.g("status", "--porcelain", "-z")
        index_before = util.sha256_file(self.repo / ".git/index")
        m = self.snap()
        self.assertEqual(util.sha256_file(self.repo / ".git/index"), index_before)
        self.assertEqual(before, self.g("status", "--porcelain", "-z"))
        self.assertEqual(set(m["sha256"]), {"staged.patch", "unstaged.patch", "files.tar", "commits.bundle"})
        landed = self.land(m)
        root = Path(landed["root"])
        self.assertEqual(workspace.verify(m, landed["cwd"]), [])
        self.assertEqual(self.g("show", ":same.txt", cwd=root), "staged")
        self.assertEqual((root / "same.txt").read_text(), "unstaged\n")
        self.assertEqual((root / "binary.bin").read_bytes(), b"\0\xfe\x02more\xff")
        self.assertEqual((root / "script").stat().st_mode & 0o777, 0o755)
        self.assertFalse((root / "gone.txt").exists())
        self.assertFalse((root / "node_modules").exists())
        self.assertFalse((root / "cache").exists())
        self.assertTrue((root / ".env").exists())
        self.assertEqual(os.readlink(root / "link"), "same.txt")
        (root / "same.txt").write_text("corrupt")
        self.assertTrue(workspace.verify(m, str(root)))

    def test_idempotent_prepare_and_checksum_rejection(self):
        self.write("same.txt", "edits\n")
        m = self.snap()
        dest = {"id": "mv-20300101T010203-worker-abcd"}
        first = self.land(m, dest)
        second = self.land(m, dest)
        self.assertEqual(first["root"], second["root"])
        self.assertEqual(len(dest["created"]), len(second["created"]))
        (self.bundle / "files.tar").write_bytes(b"corrupt")
        with self.assertRaises(errors.AirshipError):
            self.land(m, dest)

    def test_retry_preserves_a_changed_untracked_file(self):
        self.write("new", "carried")
        m = self.snap()
        dest = {"id": "mv-20300101T010203-worker-abcd"}
        result = self.land(m, dest)
        file = Path(result["root"]) / "new"
        file.write_text("new destination work")
        with self.assertRaises(errors.AirshipError):
            self.land(m, dest)
        self.assertEqual(file.read_text(), "new destination work")

    def test_thin_bundle_with_three_stores(self):
        destination = self.base / "destination"
        self.g("clone", "-q", str(self.repo), str(destination), cwd=self.base)
        base = self.g("rev-parse", "HEAD")
        self.write("unpushed", "unique commit")
        self.g("add", ".")
        self.g("commit", "-qm", "unpushed")
        self.unit["move_opts"]["have"] = [base]
        m = self.snap()
        heads = self.g("bundle", "list-heads", str(self.bundle / "commits.bundle"))
        self.assertIn(m["workspace"]["head"], heads)
        os.environ["AIRSHIP_HOME"] = str(self.base / "state-d")
        checkout.register(str(destination))
        result = workspace.land(self.ctx, m, str(self.bundle), {})
        self.assertEqual(workspace.verify(m, result["cwd"]), [])
        self.assertEqual((Path(result["root"]) / "unpushed").read_text(), "unique commit")

    def test_dirty_submodule_refusal_leave_and_clean_init(self):
        sub = self.base / "module"
        sub.mkdir()
        self.g("init", "-q", "-b", "trunk", cwd=sub)
        (sub / "file").write_text("base")
        self.g("add", ".", cwd=sub)
        self.g("commit", "-qm", "base", cwd=sub)
        self.g("-c", "protocol.file.allow=always", "submodule", "add", "-q", str(sub), "vendor/module")
        self.g("commit", "-qam", "module")
        (self.repo / "vendor/module/file").write_text("dirty work")
        with self.assertRaises(errors.AirshipError):
            self.snap()
        self.unit["move_opts"]["leave"] = ["git.submodule_dirty"]
        m = self.snap()
        self.assertTrue(any(p["why"] == "dirty submodule" for p in m["workspace"]["left_behind"]))
        with patch.dict(os.environ, {"GIT_ALLOW_PROTOCOL": "file"}):
            result = self.land(m)
        self.assertEqual((Path(result["root"]) / "vendor/module/file").read_text(), "base")
        self.assertEqual((self.repo / "vendor/module/file").read_text(), "dirty work")
        self.g("add", ".", cwd=self.repo / "vendor/module")
        self.g("commit", "-qm", "local module work", cwd=self.repo / "vendor/module")
        self.g("add", "vendor/module")
        self.unit["move_opts"]["leave"] = []
        with self.assertRaises(errors.AirshipError):
            self.snap()
        self.unit["move_opts"]["leave"] = ["git.submodule_dirty"]
        os.environ["AIRSHIP_HOME"] = str(self.base / "state-s")
        m = self.snap()
        os.environ["AIRSHIP_HOME"] = str(self.base / "state-different")
        with patch.dict(os.environ, {"GIT_ALLOW_PROTOCOL": "file"}):
            result = workspace.land(self.ctx, m, str(self.bundle), {})
        self.assertEqual((Path(result["root"]) / "vendor/module/file").read_text(), "base")
        self.assertEqual(workspace.verify(m, result["cwd"]), [])

    def test_stale_index_lock_removed_but_live_holder_refused(self):
        lock = self.repo / ".git/index.lock"
        lock.write_text("")
        os.utime(lock, (1, 1))
        with patch.object(workspace.procs, "proc_table", return_value=[]), patch.object(workspace.procs, "open_files", return_value={}):
            self.snap()
        self.assertFalse(lock.exists())
        lock.write_text("")
        os.utime(lock, (1, 1))
        with patch.object(workspace.procs, "proc_table", return_value=[{"pid": 810001}]), patch.object(workspace.procs, "open_files", return_value={810001: [str(lock)]}):
            with self.assertRaises(errors.AirshipError) as e:
                self.snap()
        self.assertEqual(e.exception.code, "blocked_wait")
        self.assertTrue(lock.exists())

    def test_subdirectory_and_home_symlink_map(self):
        (self.repo / "web").mkdir()
        self.unit["cwd"] = str(self.repo / "web")
        target = self.userhome / "data"
        (self.repo / "absolute").symlink_to(target)
        m = self.snap()
        oldhome = self.userhome
        self.home_patch.stop()
        self.userhome = self.base / "different-home"
        self.userhome.mkdir()
        self.home_patch = patch("pathlib.Path.home", return_value=self.userhome)
        self.home_patch.start()
        self.addCleanup(self.home_patch.stop)
        landed = self.land(m)
        self.assertTrue(landed["cwd"].endswith("/worker/web"))
        self.assertEqual(os.readlink(Path(landed["root"]) / "absolute"), str(self.userhome / "data"))
        self.assertEqual(workspace.verify(m, landed["cwd"]), [])
        self.assertTrue(landed["path_map"].get(str(oldhome)))

    def test_intent_to_add_skip_and_assume_bits(self):
        self.write("intent", "new content\n")
        self.g("add", "-N", "intent")
        self.g("update-index", "--skip-worktree", "gone.txt")
        self.g("update-index", "--assume-unchanged", "binary.bin")
        self.write("gone.txt", "hidden change\n")
        self.write("binary.bin", b"hidden\0")
        m = self.snap()
        self.assertEqual(m["workspace"]["index_bits"]["intent_to_add"], ["intent"])
        landed = self.land(m)
        self.assertEqual(workspace.verify(m, landed["cwd"]), [])
        self.assertEqual((Path(landed["root"]) / "gone.txt").read_text(), "hidden change\n")

    def test_shared_cutoff_preserves_old_source_changes(self):
        self.unit["other_cwds"] = [str(self.repo)]
        self.write("same.txt", "old edit\n")
        os.utime(self.repo / "same.txt", (1, 1))
        self.write("fresh", "new edit\n")
        m = self.snap()
        self.assertEqual(m["workspace"]["mode"], "git-shared")
        self.assertNotIn("same.txt", m["workspace"]["digests"])
        landed = self.land(m)
        self.assertEqual(landed["branch"], "airship/worker")
        self.assertEqual((Path(landed["root"]) / "same.txt").read_text(), "base\n")
        self.assertEqual((self.repo / "same.txt").read_text(), "old edit\n")

    def test_branch_checked_out_elsewhere_renames_without_reset(self):
        checkout.register(str(self.repo))
        self.write("same.txt", "edit\n")
        m = self.snap()
        dest = {"id": "mv-20300101T010203-worker-abcd"}
        root = self.base / "state-s"
        os.environ["AIRSHIP_HOME"] = str(root)
        result = workspace.land(self.ctx, m, str(self.bundle), dest)
        self.assertEqual(result["branch"], "airship/worker/fix")
        self.assertEqual((self.repo / "same.txt").read_text(), "edit\n")

    def test_branch_fast_forward_and_divergence(self):
        other = self.base / "clone"
        self.g("clone", "-q", str(self.repo), str(other), cwd=self.base)
        self.write("newcommit", "new")
        self.g("add", ".")
        self.g("commit", "-qm", "ahead")
        m = self.snap()
        os.environ["AIRSHIP_HOME"] = str(self.base / "state-d")
        checkout.register(str(other))
        # Detach the destination checkout so its fix branch can fast-forward safely.
        self.g("checkout", "-q", "--detach", cwd=other)
        oldhead = self.g("rev-parse", "HEAD", cwd=other)
        result = workspace.land(self.ctx, m, str(self.bundle), {"id": "mv-20300101T010203-worker-abcd"})
        self.assertEqual(result["branch"], "fix")
        self.assertEqual(self.g("rev-parse", "HEAD", cwd=other), oldhead)
        self.assertEqual(self.g("rev-parse", "fix", cwd=other), m["workspace"]["head"])

    def test_default_branch_gets_unit_branch(self):
        self.g("remote", "add", "upstream", str(self.base / "unused.git"))
        self.g("update-ref", "refs/remotes/upstream/trunk", "HEAD")
        self.g("symbolic-ref", "refs/remotes/upstream/HEAD", "refs/remotes/upstream/trunk")
        self.g("checkout", "-q", "trunk")
        m = self.snap()
        with patch.object(checkout, "can_reach", return_value=False):
            result = self.land(m)
        self.assertEqual(result["branch"], "airship/worker")

    def test_no_bundle_if_destination_has_head(self):
        self.unit["move_opts"]["have"] = [self.g("rev-parse", "HEAD")]
        m = self.snap()
        self.assertNotIn("commits.bundle", m["sha256"])
        os.environ["AIRSHIP_HOME"] = str(self.base / "state-d")
        checkout.register(str(self.repo))
        result = workspace.land(self.ctx, m, str(self.bundle), {})
        self.assertEqual(workspace.verify(m, result["cwd"]), [])

    def test_sparse_checkout(self):
        self.write("keep/a", "one")
        self.write("drop/b", "two")
        self.g("add", ".")
        self.g("commit", "-qm", "dirs")
        self.g("sparse-checkout", "init", "--cone")
        self.g("sparse-checkout", "set", "keep")
        m = self.snap()
        result = self.land(m)
        self.assertEqual(workspace.verify(m, result["cwd"]), [])
        self.assertTrue((Path(result["root"]) / "keep/a").exists())
        self.assertFalse((Path(result["root"]) / "drop/b").exists())

    def test_none_and_directory_fallback(self):
        self.assertEqual(workspace.classify(str(self.userhome), {}), "none")
        self.assertEqual(workspace.classify(str(self.repo), self.unit), "git-sole")
        self.assertEqual(workspace.classify(str(self.repo), {**self.unit, "other_cwds": [str(self.repo / "web")]}), "git-shared")
        folder = self.userhome / "notes"
        folder.mkdir()
        (folder / "f").write_text("notes")
        self.unit["cwd"] = str(folder)
        m = self.snap()
        result = self.land(m)
        self.assertTrue(result["root"].endswith("workspaces/worker"))
        self.assertEqual((Path(result["root"]) / "f").read_text(), "notes")

    def test_directory_empty_dirs_and_mode_are_carried(self):
        directory = self.userhome / "directory"
        empty = directory / "empty"
        empty.mkdir(parents=True)
        empty.chmod(0o700)
        self.unit["cwd"] = str(directory)
        m = self.snap()
        result = self.land(m)
        self.assertTrue((Path(result["root"]) / "empty").is_dir())
        self.assertEqual((Path(result["root"]) / "empty").stat().st_mode & 0o777, 0o700)

    def test_directory_lands_at_free_relative_path_and_retry_reuses_it(self):
        source = self.userhome / "notes"
        source.mkdir()
        (source / "file").write_text("notes")
        self.unit["cwd"] = str(source)
        m = self.snap()
        destination_home = self.base / "destination-home"
        destination_home.mkdir()
        dest = {"name": "worker"}
        os.environ["AIRSHIP_HOME"] = str(self.base / "state-d")
        with patch("pathlib.Path.home", return_value=destination_home):
            first = workspace.land(self.ctx, m, str(self.bundle), dest)
            second = workspace.land(self.ctx, m, str(self.bundle), dest)
        self.assertEqual(first["root"], str(destination_home / "notes"))
        self.assertEqual(second["root"], first["root"])

    def test_caps_nested_and_git_operation_refusals(self):
        self.write("fresh", "some bytes")
        self.unit["move_opts"]["max_carry_mb"] = 0
        with self.assertRaises(errors.AirshipError):
            self.snap()
        self.unit["move_opts"] = {}
        nested = self.repo / "nested"
        nested.mkdir()
        self.g("init", "-q", cwd=nested)
        with self.assertRaises(errors.AirshipError):
            self.snap()
        self.unit["move_opts"]["leave"] = ["ws.nested_repo"]
        m = self.snap()
        self.assertEqual(m["workspace"]["left_behind"][0]["path"], "nested/")
        (self.repo / ".git/MERGE_HEAD").write_text(self.g("rev-parse", "HEAD"))
        with self.assertRaises(errors.AirshipError):
            self.snap()

    def test_owned_release_changed_workspace_kept_and_backup_ref(self):
        source, _ = worktree.prepare(self.ctx, "worktree", {"name": "worker", "cwd": str(self.repo), "branch": "owned"})
        self.unit.update(cwd=source, owns_worktree=True)
        m = self.snap()
        self.assertEqual(m["workspace"]["mode"], "git-owned")
        (Path(source) / "fresh").write_text("late change")
        rec = {"id": "mv-20300101T010203-worker-abcd", "manifest": m,
               "bundle_dir": str(self.bundle), "spec": {"branch_created": "owned"}}
        with patch("airship.moves.freeze.containers", return_value=[]):
            result = workspace.release(self.ctx, rec)
        self.assertTrue(Path(source).exists())
        self.assertIn("changed since freeze", result["notes"][0])
        self.assertEqual(self.g("rev-parse", "refs/airship/moves/" + rec["id"]), m["workspace"]["head"])

    def test_owned_release_unchanged_removes_only_created_branch(self):
        source, _ = worktree.prepare(self.ctx, "worktree", {"name": "worker", "cwd": str(self.repo), "branch": "owned"})
        (Path(source) / "fresh").write_text("edit")
        self.unit.update(cwd=source, owns_worktree=True)
        m = self.snap()
        rec = {"id": "mv-20300101T010203-worker-abcd", "manifest": m,
               "bundle_dir": str(self.bundle), "spec": {"branch_created": "owned"}}
        with patch("airship.moves.freeze.containers", return_value=[]):
            workspace.release(self.ctx, rec)
        self.assertFalse(Path(source).exists())
        result = subprocess.run(["git", "-C", str(self.repo), "show-ref", "--verify", "refs/heads/owned"], capture_output=True)
        self.assertNotEqual(result.returncode, 0)

    def test_abort_salvages_changed_worktree_and_keeps_object_store(self):
        m = self.snap()
        result = self.land(m)
        (Path(result["root"]) / "new").write_text("new work")
        cleanup = workspace.abort(self.ctx, {**result, "id": "mv-20300101T010203-worker-abcd"})
        self.assertEqual(len(cleanup["salvage"]), 1)
        saved = Path(cleanup["salvage"][0])
        self.assertEqual((saved / "new").read_text(), "new work")
        self.assertEqual(self.g("rev-parse", "HEAD", cwd=saved), m["workspace"]["head"])

    def test_abort_unchanged_removes_created_paths(self):
        m = self.snap()
        result = self.land(m)
        cleanup = workspace.abort(self.ctx, {**result, "id": "mv-20300101T010203-worker-abcd"})
        self.assertFalse(Path(result["root"]).exists())
        self.assertFalse(cleanup["salvage"])
        self.assertEqual(workspace.abort(self.ctx, {**result, "id": "mv-20300101T010203-worker-abcd"})["salvage"], [])

    def test_abort_preserves_a_mirror_with_new_refs(self):
        m = self.snap()
        m["workspace"]["identity"].pop("home_rel", None)
        result = self.land(m)
        mirror = next(c["path"] for c in result["created"] if c["kind"] == "mirror")
        self.g("update-ref", "refs/heads/new-work", m["workspace"]["head"], cwd=mirror)
        cleaned = workspace.abort(self.ctx, {**result, "id": "mv-20300101T010203-worker-abcd"})
        self.assertIn(mirror, cleaned["salvage"])
        self.assertEqual(self.g("rev-parse", "refs/heads/new-work", cwd=mirror), m["workspace"]["head"])


class TestCarry(WorkspaceFixture):
    def test_ignored_caps_and_generated_directories(self):
        self.write(".env", "a" * 20)
        self.write("cache/CACHEDIR.TAG", "generated")
        self.write("cache/secret", "skip")
        self.write("node_modules/a", "skip")
        self.write("large/huge", b"x" * 100)
        selected = carry.select_ignored(str(self.repo), carry=[], skip=[], max_mb=0.00005)
        self.assertEqual(selected["carry"], [".env"])
        self.assertTrue(any(p["why"] == "over per-file cap" for p in selected["not_carried"]))
        for i in range(2001):
            self.write("large/" + str(i), "")
        selected = carry.select_ignored(str(self.repo), carry=[], skip=[], max_mb=10)
        self.assertTrue(any(p["why"] == "looks generated" for p in selected["not_carried"]))

    def test_tar_preserves_exec_mode_and_rejects_traversal(self):
        file = self.write("executable", "true")
        file.chmod(0o755)
        archive = self.base / "files.tar"
        info = carry.build_tar(str(self.repo), ["executable"], str(archive))
        self.assertEqual(info["sha256"], util.sha256_file(archive))
        target = self.base / "extract"
        carry.extract_tar(str(archive), str(target))
        self.assertEqual((target / "executable").stat().st_mode & 0o777, 0o755)
        with tarfile.open(archive, "w") as tf:
            member = tarfile.TarInfo("../outside")
            member.size = 1
            tf.addfile(member, io.BytesIO(b"x"))
        with self.assertRaises(errors.AirshipError):
            carry.extract_tar(str(archive), str(target))
        self.assertFalse((self.base / "outside").exists())

    def test_tar_rejects_external_symlink_and_devices(self):
        archive = self.base / "bad.tar"
        for kind in (tarfile.SYMTYPE, tarfile.CHRTYPE, tarfile.LNKTYPE):
            with tarfile.open(archive, "w") as tf:
                member = tarfile.TarInfo("escape")
                member.type = kind
                member.linkname = "/etc/passwd"
                tf.addfile(member)
            with self.assertRaises(errors.AirshipError):
                carry.extract_tar(str(archive), str(self.base / "dest"))

    def test_case_collision_in_parent_and_unicode(self):
        self.assertEqual(carry.case_collisions(["Web/a", "web/b"]), [["Web", "web"]])
        self.assertTrue(carry.case_collisions(["é", "e\u0301"]))
        self.assertEqual(carry.case_collisions(["web/a", "web/b"]), [])


if __name__ == "__main__":
    unittest.main()
