"""Real adapters, fake executable runtimes, real isolated terminal panes."""
import json
import os
import unittest

from tests.e2e.harness import Cluster, eventually


class RuntimeGate(unittest.TestCase):
    watchdog_seconds = 90

    def setUp(self):
        self.cluster = Cluster(os.environ.get("AIRSHIP_E2E_FRAMEWORK", "default"))
        self.addCleanup(self.cluster.close)
        self.cluster.install()
        self.a = self.cluster.controller

    def test_s01_s06_emulated_argv_defaults_and_dialogs(self):
        for runtime in ("claude", "codex"):
            with self.subTest(runtime=runtime):
                self.a.start(runtime, runtime)
                argv = self.a.read(f"units/{runtime}/stub-argv.json")
                self.assertNotIn("--model", argv)
                self.assertNotIn("-m", argv)
                self.assertFalse(any("bypass" in arg or "skip-permissions" in arg for arg in argv))
                self.assertIn("--permission-mode" if runtime == "claude" else "-a", argv)
                self.a.run(["send", runtime, "--text", "@dialog permission"]).expect()
                # Submission acknowledges input, not completion of its turn.
                # Notification hooks can report a permission before the TUI
                # has drawn the choices; wait for the actual rendered dialog.
                def rendered_dialog():
                    blocked = self.a.run(["dialog", runtime]).expect()["blocked"]
                    return blocked if blocked and len(blocked["options"]) >= 2 else None
                dialog = eventually(rendered_dialog, timeout=20)
                self.assertEqual(dialog["kind"], "permission")
                self.assertGreaterEqual(len(dialog["options"]), 2)
                self.a.run(["dialog", runtime, "--choose", "1", "--fingerprint", "stale", "--operator"]).expect(5, "dialog_changed")
                self.a.run(["dialog", runtime, "--choose", "1", "--fingerprint", dialog["fingerprint"], "--operator"]).expect()

    def test_s04_busy_queue_and_draft_gate(self):
        self.a.start()
        # Keep the turn busy until the assertions finish, independent of CPU
        # scheduling. Escape releases it explicitly instead of racing a timer.
        self.a.run(["send", "worker", "--text", "@busy 60"]).expect()
        eventually(lambda: self.a.read("state/worker.json")["state"] == "working")
        self.a.run(["send", "worker", "--text", "blocked"]).expect(5, "busy")
        queued = self.a.run(["send", "worker", "--text", "queued once", "--queue"]).expect()
        self.assertEqual(queued["result"], "queued")
        interrupted = self.a.tmux("send-keys", "-t", "worker", "Escape")
        self.assertEqual(interrupted.returncode, 0, interrupted.stderr)
        # Native idle is saved before Stop finishes. Tick must see the CLI's
        # ready gate open before it can drain the queued message.
        self.a.run(["wait", "worker", "--until", "ready", "--timeout", "30s"], timeout=35).expect()
        self.a.run(["tick", "--fast"]).expect()
        eventually(lambda: "queued once" in self.a.received("worker"))
        self.a.run(["tick", "--fast"]).expect()
        self.assertEqual(self.a.received("worker").count("queued once"), 1)
        self.a.run(["wait", "worker", "--until", "ready", "--timeout", "30s"], timeout=35).expect()
        self.a.run(["send", "worker", "--text", "@draft unfinished"]).expect()
        # The submit acknowledgement precedes Stop; a busy rejection is still
        # correct until the draft-producing turn has actually finished.
        eventually(lambda: self.a.read("units/worker/stub-state.json").get("draft") == "unfinished"
                   and self.a.read("state/worker.json").get("state") == "idle", timeout=20)
        before = self.a.received("worker")
        self.a.run(["send", "worker", "--text", "do not overwrite"]).expect(5, "draft_in_input")
        self.assertEqual(self.a.received("worker"), before)

    def test_s07_stub_roster_and_invalid_effort(self):
        roster = self.a.run(["models", "ls", "--runtime", "codex", "--refresh"]).expect()
        self.assertTrue(roster["hosts"][0]["runtimes"]["codex"]["models"])
        self.a.run(["start", "invalid", "--host", "box-a", "--runtime", "stub", "--effort", "impossible"]).expect(2, "invalid_effort")
