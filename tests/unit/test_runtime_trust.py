"""Native trust keys for real repositories without starting either runtime."""
import os
import subprocess
import tomllib
from unittest import mock

from airship import paths, store
from airship.model import LaunchSpec
from airship.runtimes.claude.adapter import Claude
from airship.runtimes.codex.adapter import Codex
from tests.unit.test_runtimes_base import _RuntimeTest


class TestRuntimeTrust(_RuntimeTest):
    def setUp(self):
        super().setUp()
        os.environ.pop("CLAUDE_CONFIG_DIR", None)
        self.enterContext(mock.patch.object(Codex, "probe", return_value={"trust_override": True}))
        self.enterContext(mock.patch.object(Claude, "probe", return_value={}))
        self.main = self.root / "project"
        self.main.mkdir()
        self.git("init", str(self.main))
        self.git("-C", str(self.main), "-c", "user.name=Test User", "-c",
                 "user.email=test@example.invalid", "commit", "--allow-empty", "-m", "Initialize")
        self.linked = self.root / "worktrees" / "task"
        self.git("-C", str(self.main), "worktree", "add", "-b", "task", str(self.linked))

    def git(self, *args):
        return subprocess.run(["git", *args], cwd=self.root, check=True,
                              stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, timeout=10)

    def assert_trust(self, cwd, expected):
        expected = str(expected.resolve())
        for resuming in (False, True):
            with self.subTest(resuming=resuming):
                spec = LaunchSpec("sample", "agent", str(cwd), str(paths.unit_dir("sample")),
                                  resume_id="session-one" if resuming else None)
                runtime = Codex()
                plan = (runtime.resume if resuming else runtime.launch)(spec)
                overrides = [a for a in plan.argv if a.startswith("projects.")]
                self.assertEqual(len(overrides), 1)
                self.assertEqual(tomllib.loads(overrides[0]),
                                 {"projects": {expected: {"trust_level": "trusted"}}})
                self.assertFalse((self.root / "codex" / "config.toml").exists())
                runtime = Claude()
                (runtime.resume if resuming else runtime.launch)(spec)
                # Claude trusts the launch directory as well as the checkout root.
                keys = list(dict.fromkeys((os.path.realpath(cwd), expected)))
                data = store.read_json(self.root / ".claude.json")
                self.assertEqual(data["projects"], {k: {"hasTrustDialogAccepted": True} for k in keys})
                records = store.read_json(paths.install_file())["outside"]
                self.assertEqual([r["key"] for r in records if r["kind"] == "claude_trust"], keys)

    def test_linked_worktree_uses_main_checkout(self):
        self.assertTrue((self.linked / ".git").is_file())
        self.assert_trust(self.linked, self.main)

    def test_linked_worktree_subdirectory_uses_main_checkout(self):
        nested = self.linked / "src"
        nested.mkdir()
        self.assert_trust(nested, self.main)

    def test_regular_repository_uses_checkout_root(self):
        self.assert_trust(self.main, self.main)

    def test_regular_repository_subdirectory_uses_checkout_root(self):
        nested = self.main / "src"
        nested.mkdir()
        self.assert_trust(nested, self.main)

    def test_symlink_to_linked_worktree_uses_main_checkout(self):
        alias = self.root / "alias"
        alias.symlink_to(self.linked, target_is_directory=True)
        self.assert_trust(alias, self.main)

    def test_relative_gitdir_pointer_uses_main_checkout(self):
        marker = self.linked / ".git"
        gitdir = marker.read_text().strip()[7:].strip()
        marker.write_text("gitdir: " + os.path.relpath(gitdir, self.linked.resolve()) + "\n")
        self.assert_trust(self.linked, self.main)

    def test_non_repository_uses_current_directory(self):
        directory = self.root / "plain"
        directory.mkdir()
        self.assert_trust(directory, directory)

    def test_broken_gitdir_falls_back_to_current_directory(self):
        (self.linked / ".git").write_text("gitdir: missing\n")
        self.assert_trust(self.linked, self.linked)

    def test_unregistered_gitdir_does_not_trust_another_repository(self):
        directory = self.root / "unregistered"
        directory.mkdir()
        (directory / ".git").write_text((self.linked / ".git").read_text())
        self.assert_trust(directory, directory)
