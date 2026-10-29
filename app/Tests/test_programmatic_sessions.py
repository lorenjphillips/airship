"""Exercise the production parent graph and access rules without an app or XCTest."""
from pathlib import Path
import subprocess
import tempfile
import unittest

from native_sources import activity_labels

APP = Path(__file__).resolve().parents[1]


class ProgrammaticTests(unittest.TestCase):
    def test_tree_and_access(self):
        with tempfile.TemporaryDirectory(prefix="airship-session-tree-") as directory:
            executable = Path(directory) / "sessions"
            labels = activity_labels(directory)
            sources = [labels] + [APP / "Sources/Airship" / name for name in ("Model.swift", "ProgrammaticSessions.swift")]
            result = subprocess.run(["nice", "-n", "10", "swiftc", "-swift-version", "5", *map(str, sources),
                                     str(APP / "Tests/ProgrammaticHarness.swift"), "-o", str(executable)],
                                    stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=600)
            self.assertEqual(result.returncode, 0, result.stderr)
            result = subprocess.run([str(executable)], stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("checks passed", result.stdout)
            print(result.stdout.strip())


if __name__ == "__main__":
    unittest.main()
