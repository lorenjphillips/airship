"""Dialog delivery against real disposable tmux panes and emulated runtime TUIs."""
import os
import unittest

from tests.e2e.harness import Cluster, eventually


class DialogDelivery(unittest.TestCase):
    watchdog_seconds = 120

    def setUp(self):
        self.cluster = Cluster(os.environ.get("AIRSHIP_E2E_FRAMEWORK", "none"))
        self.addCleanup(self.cluster.close)
        self.cluster.install()
        self.host = self.cluster.controller

    def test_choose_retry_external_close_and_mismatch(self):
        for runtime, kind, choice in (("claude", "permission", 2), ("codex", "trust", 1)):
            with self.subTest(runtime=runtime):
                self.host.start(runtime, runtime)
                self.host.run(["send", runtime, "--text", "@dialog " + kind]).expect()
                def rendered():
                    blocked = self.host.run(["dialog", runtime]).expect()["blocked"]
                    return blocked if blocked and len(blocked["options"]) >= 2 else None
                blocked = eventually(rendered, timeout=20)
                args = ["dialog", runtime, "--choose", str(choice), "--fingerprint", blocked["fingerprint"], "--operator"]
                self.host.run([*args[:4], "--fingerprint", "mismatch", "--operator"]).expect(5, "dialog_changed")
                self.assertEqual(self.host.read(f"units/{runtime}/stub-state.json").get("choices", []), [])
                self.host.run(args).expect()
                self.host.run(args).expect()  # no second key, even after the composer is live
                saved = self.host.read(f"units/{runtime}/stub-state.json")
                self.assertEqual(saved["choices"], [{"kind": kind, "choice": choice}])
                self.assertEqual(saved["draft"], "")
                self.assertEqual(saved["received"], 1)
                # A different dialog is closed by another actor. No receipt can prove our answer.
                self.host.run(["wait", runtime, "--until", "ready", "--timeout", "30s"], timeout=35).expect()
                self.host.run(["send", runtime, "--text", "@dialog question"]).expect()
                changed = eventually(rendered, timeout=20)
                self.host.tmux("send-keys", "-t", runtime, "Enter")
                eventually(lambda: self.host.read(f"units/{runtime}/stub-state.json").get("status") == "idle")
                self.host.run(["dialog", runtime, "--choose", "1", "--fingerprint", changed["fingerprint"], "--operator"]).expect(5, "dialog_closed")
                self.assertEqual(self.host.read(f"units/{runtime}/stub-state.json")["draft"], "")
