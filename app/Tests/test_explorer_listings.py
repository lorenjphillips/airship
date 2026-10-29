"""Exercise the production Explorer loader without compiling SwiftUI or the app package."""
from pathlib import Path
import os
import subprocess
import tempfile
import unittest

APP = Path(__file__).resolve().parents[1]


class ExplorerListingTests(unittest.TestCase):
    def test_production_loader(self):
        source = (APP / "Sources/Airship/Explorer.swift").read_text()
        loader = source[source.index("@MainActor @Observable\nfinal class ExplorerListings"):
                        source.index("/// One file or folder:")]
        with tempfile.TemporaryDirectory(prefix="airship-explorer-") as temporary:
            root = Path(temporary)
            production = root / "ExplorerListings.swift"
            production.write_text("import Foundation\nimport Observation\n" + loader)
            executable = root / "explorer"
            build = subprocess.run(
                ["swiftc", "-swift-version", "5", str(production),
                 str(APP / "Tests/ExplorerListingHarness.swift"), "-o", str(executable)],
                stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60)
            self.assertEqual(build.returncode, 0, build.stderr)
            home = root / "home"
            home.mkdir()
            fixture = root / "fixture"
            fixture.mkdir()
            env = {**os.environ, "HOME": str(home), "CFFIXED_USER_HOME": str(home),
                   "AIRSHIP_HOME": str(home / ".airship"), "AIRSHIP_TEST_NO_SERVICES": "1"}
            result = subprocess.run([str(executable), str(fixture)], env=env,
                                    stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=15)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            print(result.stdout.strip())


if __name__ == "__main__":
    unittest.main()
