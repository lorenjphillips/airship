"""Compile production matching and dispatch metadata without XCTest or a window."""
from pathlib import Path
import json
import os
import subprocess
import tempfile
import unittest

APP = Path(__file__).resolve().parents[1]


class ComposerCommandsTests(unittest.TestCase):
    def test_matching_and_invocation_contract(self):
        with tempfile.TemporaryDirectory(prefix="airship-composer-") as tmp:
            exe = Path(tmp) / "composer"
            result = subprocess.run(["lockf", str(Path.home() / "airship-swift.lock"), "nice", "-n", "10", "swiftc", "-swift-version", "5",
                                     str(APP / "Sources/Airship/ComposerCommand.swift"), str(APP / "Tests/ComposerCommandsHarness.swift"), "-o", str(exe)],
                                    stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=600)
            self.assertEqual(result.returncode, 0, result.stderr)
            result = subprocess.run([str(exe)], stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("composer checks passed", result.stdout)
            print(result.stdout.strip())

    def trace(self, screen, keys):
        override = os.environ.get("AIRSHIP_PREVIEW_BINARY")
        if override:
            binary = Path(override)
            self.assertTrue(binary.is_file(), "AIRSHIP_PREVIEW_BINARY must name the current built app")
        else:
            result = subprocess.run(["swift", "build", "--show-bin-path"], cwd=APP, stdin=subprocess.DEVNULL,
                                    capture_output=True, text=True, timeout=120)
            binary = Path(result.stdout.strip()) / "Airship"
            if result.returncode or not binary.exists():
                self.skipTest("no built Airship preview binary")
        with tempfile.TemporaryDirectory(prefix="airship-slash-keys-") as tmp:
            snapshot = Path(tmp) / "preview.png"
            env = {**os.environ, "HOME": tmp, "CFFIXED_USER_HOME": tmp, "AIRSHIP_HOME": tmp + "/.airship",
                   "AIRSHIP_MOCK": "1", "AIRSHIP_PREVIEW": "1", "AIRSHIP_PREVIEW_SCREEN": screen,
                   "AIRSHIP_KEYS": keys, "AIRSHIP_PREVIEW_TRACE": "1", "AIRSHIP_SNAPSHOT_DELAY": "4",
                   "AIRSHIP_SNAPSHOT": str(snapshot), "AIRSHIP_SIZE": "small"}
            result = subprocess.run([str(binary)], cwd=APP, env=env, stdin=subprocess.DEVNULL,
                                    capture_output=True, text=True, timeout=20)
            self.assertEqual(result.returncode, 0, result.stderr[-3000:])
            trace = json.loads(snapshot.with_suffix(".json").read_text())
            self.assertFalse(any(c and c[0] in {"start", "stop", "attach", "unit-commands"} for c in trace["mockCalls"]))
            return trace

    def test_return_completes_without_sending(self):
        trace = self.trace("chat-slash-filtered", "cmd+shift+l,return")
        self.assertEqual(trace["chatDraft"], "/review-changes ")
        self.assertFalse(any(c and c[0] == "send" for c in trace["mockCalls"]))

    def test_arrows_and_tab_complete(self):
        trace = self.trace("chat-slash-long", "cmd+shift+l,down,tab")
        self.assertEqual(trace["chatDraft"], "/model ")
        self.assertFalse(trace["terminalMode"])

    def test_escape_closes_and_preserves_text(self):
        trace = self.trace("chat-slash-long", "cmd+shift+l,esc")
        self.assertEqual(trace["chatDraft"], "/")
        self.assertEqual(trace["slashDismissed"], "/")

    def test_terminal_entry_uses_draft_gate_without_return(self):
        trace = self.trace("chat-slash-terminal", "cmd+shift+l,return,return")
        calls = [c for c in trace["mockCalls"] if c and c[0] == "send"]
        self.assertTrue(trace["terminalMode"])
        self.assertEqual(len(calls), 1)
        self.assertEqual(calls[0][calls[0].index("--text") + 1], "/model ")
        self.assertIn("--draft", calls[0])


if __name__ == "__main__":
    unittest.main()
