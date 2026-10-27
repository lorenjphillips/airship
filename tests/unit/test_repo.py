"""Repo identity, resolution, ownership and trust with real temporary git stores."""
from __future__ import annotations

import os
from pathlib import Path
from unittest.mock import patch
import unittest

from airship import errors, paths, util
from airship.repo import checkout, identity, worktree
from tests.fakes.clock import FakeClock
from tests.unit.test_moves_workspace import WorkspaceFixture


class TestRepo(WorkspaceFixture):
    def test_url_normalization_and_alias_without_connection(self):
        identity._ssh_hostname.cache_clear()
        with patch.object(util, "run", return_value=util.Proc(0, "hostname forge.example\n", "")) as probe:
            self.assertEqual(identity.normalize_url("git@alias:Owner/App.git/"), "forge.example/Owner/App")
            self.assertEqual(identity.normalize_url("ssh://git@alias:2222/Owner/App.git"), "forge.example/Owner/App")
            self.assertEqual(probe.call_count, 1)
        self.assertEqual(identity.normalize_url("https://name:token@FORGE.EXAMPLE:443/Owner/App.git/"), "forge.example/Owner/App")
        self.assertEqual(identity.normalize_url("file:///tmp/app.git"), "/tmp/app")
        self.assertEqual(identity.normalize_url(""), "")

    def test_identity_fork_and_default_branch_upstream(self):
        remote = self.base / "remote.git"
        self.g("clone", "-q", "--bare", str(self.repo), str(remote), cwd=self.base)
        self.g("remote", "add", "upstream", str(remote))
        self.g("fetch", "-q", "upstream")
        self.g("symbolic-ref", "refs/remotes/upstream/HEAD", "refs/remotes/upstream/trunk")
        self.g("branch", "--set-upstream-to", "upstream/fix", "fix")
        ident = identity.identity(str(self.repo))
        self.assertEqual(ident["upstream_remote"], "upstream")
        self.assertEqual(ident["default_branch"], "trunk")
        self.assertEqual(len(ident["roots"]), 1)
        fork = self.base / "fork"
        self.g("clone", "-q", str(self.repo), str(fork), cwd=self.base)
        self.g("remote", "set-url", "origin", str(self.base / "fork.git"), cwd=fork)
        self.assertTrue(identity._same_repo(ident, identity.identity(str(fork))))
        self.assertEqual(checkout.branch_holder(str(self.repo), "fix"), str(self.repo))

    def test_resolution_config_index_same_relative_and_mirror_order(self):
        remote = self.base / "remote.git"
        self.g("clone", "-q", "--bare", str(self.repo), str(remote), cwd=self.base)
        self.g("remote", "add", "upstream", str(remote))
        ident = identity.identity(str(self.repo))
        clones = []
        for name in ("configured", "indexed"):
            clone = self.base / name
            self.g("clone", "-q", str(remote), str(clone), cwd=self.base)
            clones.append(clone)
        configured, indexed = clones
        self.ctx.cfg.raw["hosts"]["local"]["repos"] = {identity.normalize_url(str(remote)): str(configured)}
        checkout.register(str(indexed))
        self.assertEqual(checkout.resolve(self.ctx, ident), str(configured))
        self.ctx.cfg.raw["hosts"]["local"]["repos"] = {}
        self.assertEqual(checkout.resolve(self.ctx, ident), str(indexed))
        os.environ["AIRSHIP_HOME"] = str(self.base / "empty")
        ident["home_rel"] = "src/app"
        self.assertEqual(checkout.resolve(self.ctx, ident), str(self.repo))
        ident.pop("home_rel")
        mirror = checkout.ensure_mirror(self.ctx, ident)
        self.assertTrue(Path(mirror).is_dir())
        self.assertEqual(checkout.resolve(self.ctx, ident), mirror)

    def test_unreachable_mirror_imports_full_bundle(self):
        m = self.snap()
        ident = m["workspace"]["identity"]
        os.environ["AIRSHIP_HOME"] = str(self.base / "mirror-state")
        mirror = checkout.ensure_mirror(self.ctx, ident, str(self.bundle / "commits.bundle"))
        self.assertEqual(self.g("rev-parse", "FETCH_HEAD", cwd=mirror), m["workspace"]["head"])
        self.assertEqual(self.g("rev-parse", "--is-bare-repository", cwd=mirror), "true")

    def test_remote_reachability_cache_expires(self):
        clock = FakeClock()
        previous = util.set_clock(clock)
        self.addCleanup(lambda: util.set_clock(previous))
        checkout._reach.clear()
        with patch("airship.repo.checkout._run", return_value=util.Proc(0, "head", "")) as run:
            self.assertTrue(checkout.can_reach("https://forge.example/app"))
            self.assertTrue(checkout.can_reach("https://forge.example/app"))
            self.assertEqual(run.call_count, 1)
            clock.sleep(601)
            self.assertTrue(checkout.can_reach("https://forge.example/app"))
            self.assertEqual(run.call_count, 2)
            self.assertEqual(run.call_args.kwargs["timeout"], 15)

    def test_trust_records_identity_and_realpath(self):
        alias = self.base / "alias"
        alias.symlink_to(self.repo, target_is_directory=True)
        self.assertFalse(checkout.trusted(str(self.repo)))
        record = checkout.trust(str(alias))
        self.assertEqual(record["path"], str(self.repo))
        self.assertTrue(checkout.trusted(str(self.repo)))
        subdir = self.repo / "web"
        subdir.mkdir()
        self.assertTrue(checkout.trusted(str(subdir)))
        self.assertEqual(len(checkout.trust_list()), 1)
        self.assertTrue(checkout.untrust(str(alias)))
        self.assertFalse(checkout.untrust(str(alias)))
        with self.assertRaises(errors.AirshipError):
            checkout.trust(str(self.base))

    def test_worktree_strategies_reuse_and_guarded_removal(self):
        self.assertEqual(worktree.prepare(self.ctx, "caller", {"cwd": str(self.repo)}), (str(self.repo), False))
        self.assertEqual(worktree.prepare(self.ctx, "repo", {"cwd": str(self.repo)}), (str(self.repo), False))
        path, owned = worktree.prepare(self.ctx, "none", {"name": "isolated"})
        self.assertFalse(owned)
        self.assertTrue(Path(path).is_dir())
        path, owned = worktree.prepare(self.ctx, "worktree", {"cwd": str(self.repo), "name": "worker", "branch": "topic"})
        self.assertTrue(owned)
        self.assertEqual(worktree.prepare(self.ctx, "caller", {"name": "worker", "cwd": path}), (path, True))
        self.assertEqual(checkout.branch_holder(str(self.repo), "topic"), path)
        self.assertEqual(worktree.prepare(self.ctx, "worktree", {"cwd": str(self.repo), "name": "worker", "branch": "topic"}), (path, True))
        digest = worktree._digest(path)
        (Path(path) / "late").write_text("changed")
        self.assertFalse(worktree.remove_if_unchanged(path, digest))
        (Path(path) / "late").unlink()
        self.assertTrue(worktree.remove_if_unchanged(path, digest))
        self.assertFalse(worktree.remove_if_unchanged(path, digest))
        self.assertFalse(worktree.remove_if_unchanged(str(self.repo), worktree._digest(str(self.repo))))

    def test_default_ref_and_taken_path(self):
        self.g("remote", "add", "upstream", str(self.base / "unused"))
        self.g("update-ref", "refs/remotes/upstream/trunk", "HEAD")
        self.g("symbolic-ref", "refs/remotes/upstream/HEAD", "refs/remotes/upstream/trunk")
        path, _ = worktree.prepare(self.ctx, "worktree", {"cwd": str(self.repo), "name": "worker", "base": "@default", "detach": True})
        self.assertEqual(self.g("rev-parse", "HEAD", cwd=path), self.g("rev-parse", "HEAD"))
        taken = Path(path).parent / "taken"
        taken.mkdir(parents=True)
        with self.assertRaises(errors.AirshipError):
            worktree.prepare(self.ctx, "worktree", {"cwd": str(self.repo), "name": "taken"})

    def test_default_base_without_remote_or_head_is_actionable(self):
        opts = {"cwd": str(self.repo), "name": "w", "base": "@default", "detach": True}
        with self.assertRaises(errors.AirshipError) as cm:
            worktree.prepare(self.ctx, "worktree", opts)
        e = cm.exception
        self.assertEqual((e.kind, e.code), ("refused", "requirement_missing"))
        self.assertIn("git remote add origin", e.hint)
        self.assertEqual(e.details, {"repo": str(self.repo), "remote": None})
        self.g("remote", "add", "origin", str(self.base / "unused"))
        with self.assertRaises(errors.AirshipError) as cm:
            worktree.prepare(self.ctx, "worktree", opts)
        e = cm.exception
        self.assertEqual(e.hint, "run git remote set-head origin --auto")
        self.assertEqual(e.details, {"repo": str(self.repo), "remote": "origin"})

    def test_git_reads_disable_prompts_and_index_locking(self):
        from airship.repo.git import git
        with patch.object(util, "run", return_value=util.Proc(0, "", "")) as run:
            git(str(self.repo), "status")
        env = run.call_args.kwargs["env"]
        self.assertEqual(env["GIT_TERMINAL_PROMPT"], "0")
        self.assertEqual(env["GIT_OPTIONAL_LOCKS"], "0")
        self.assertEqual(env["GCM_INTERACTIVE"], "never")


if __name__ == "__main__":
    unittest.main()
