"""Installed move protocol: live-copy safety, workspace integrity and recovery."""
import json
import os
import unittest
from pathlib import Path

from tests.e2e.harness import Cluster, CopyLedger, eventually, execute


class MoveGate(unittest.TestCase):
    watchdog_seconds = 180
    # A move includes 13 remote phases plus verification and rollback. The
    # former 35-second limit expired in commit on an otherwise healthy move
    # when the framework matrices shared CPU with unit tests.
    move_timeout = 120

    def setUp(self):
        self.cluster = Cluster(os.environ.get("AIRSHIP_E2E_FRAMEWORK", "default"))
        self.addCleanup(self.cluster.close)
        self.cluster.install()
        self.a = self.cluster.controller
        self.b = self.cluster.hosts["box-b"]

    def prepare(self):
        launched = self.a.start("traveller", "stub", "--worktree")
        self.sid = launched["unit"]["session_id"]
        root = Path(launched["unit"]["dir"])
        (root / "README.md").write_text("staged change\n")
        cp = execute(["git", "add", "README.md"], env=self.a.env, cwd=root)
        self.assertEqual(cp.returncode, 0, cp.stderr)
        (root / "README.md").write_text("unstaged change\n")
        (root / "payload.bin").write_bytes(b"\x00\xff\x01")
        (root / "run.sh").write_text("#!/bin/sh\nexit 0\n")
        (root / "run.sh").chmod(0o755)
        (root / "linked").symlink_to("README.md")
        return root

    def test_s09_workspace_and_session_cross_home_paths(self):
        root = self.prepare()
        before = execute(["git", "write-tree"], env=self.a.env, cwd=root).stdout
        with CopyLedger(self.cluster, self.sid) as ledger:
            started = self.a.run(["move", "traveller", "--to", "box-b", "--when", "now", "--detach"]).expect()
            result = self.a.run(["move", "wait", started["move_id"], "--timeout", str(self.move_timeout)], timeout=self.move_timeout + 5)
            result.expect()
        self.assertGreaterEqual(max(ledger.samples), 1)
        state = self.b.read("state/traveller.json")
        self.assertEqual(state["session_id"], self.sid)
        landed = Path(state["dir"])
        self.assertEqual((landed / "README.md").read_text(), "unstaged change\n")
        self.assertEqual((landed / "payload.bin").read_bytes(), b"\x00\xff\x01")
        self.assertEqual((landed / "run.sh").stat().st_mode & 0o777, 0o755)
        self.assertEqual(os.readlink(landed / "linked"), "README.md")
        self.assertEqual(execute(["git", "write-tree"], env=self.b.env, cwd=landed).stdout, before)
        self.assertIn("--resume", self.b.read("units/traveller/stub-argv.json"))

    def test_s10_failed_verification_rolls_back_and_resume_is_idempotent(self):
        root = self.prepare()
        for host in self.cluster.hosts.values():
            host.env["AIRSHIP_MOVE_FAULT"] = "verify:fail"
        self.cluster._save_hosts()
        with CopyLedger(self.cluster, self.sid):
            started = self.a.run(["move", "traveller", "--to", "box-b", "--when", "now", "--detach"]).expect()
            result = self.a.run(["move", "wait", started["move_id"], "--timeout", str(self.move_timeout)], timeout=self.move_timeout + 5)
            result.expect(10, "move_rolled_back")
        mid = result.body["error"]["details"]["move_id"]
        self.assertEqual((root / "README.md").read_text(), "unstaged change\n")
        self.assertEqual(self.a.read("state/traveller.json")["session_id"], self.sid)
        for _ in range(2):
            self.a.run(["move", "resume", mid]).expect(10, "move_rolled_back")

    def test_s10_rebase_refusal_is_read_only(self):
        root = self.prepare()
        gitdir = execute(["git", "rev-parse", "--absolute-git-dir"], env=self.a.env, cwd=root).stdout.decode().strip()
        (Path(gitdir) / "rebase-merge").mkdir()
        report = self.a.run(["move", "check", "traveller", "--to", "box-b", "--leave", "git.op_in_progress"]).expect()
        self.assertEqual(report["verdict"], "fail")
        self.assertTrue(any(c["id"] == "git.op_in_progress" and c["level"] == "fail" for c in report["checks"]))
        self.assertEqual((root / "README.md").read_text(), "unstaged change\n")
