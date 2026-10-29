"""Compile the production app with a synthetic entrypoint on hosts without XCTest."""
from pathlib import Path
import os
import shutil
import subprocess
import tempfile
import unittest

APP = Path(__file__).resolve().parents[1]


class DialogRegression(unittest.TestCase):
    def test_production_state_and_launch(self):
        with tempfile.TemporaryDirectory(prefix="airship-dialog-harness-") as temporary:
            root = Path(temporary)
            sources = root / "Sources/Airship"
            shutil.copytree(APP / "Sources/Airship", sources, symlinks=False)
            launcher = sources / "AirshipApp.swift"
            launcher.write_text(launcher.read_text().replace("@main enum Launcher", "enum Launcher"))
            shutil.copy2(APP / "Tests/DialogHarness.swift", sources / "DialogHarness.swift")
            package = (APP / "Package.swift").read_text()
            package = package[:package.index('        .testTarget(')] + '    ]\n)\n'
            (root / "Package.swift").write_text(package)
            shutil.copy2(APP / "Package.resolved", root / "Package.resolved")
            cache = APP / ".build/dialog-harness-cache"
            build = subprocess.run(["lockf", str(Path.home() / "airship-swift.lock"), "nice", "-n", "10", "swift", "build", "-j", "4",
                                    "--package-path", str(root), "--scratch-path", str(cache)],
                                   stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=600)
            self.assertEqual(build.returncode, 0, build.stdout[-4000:] + build.stderr[-4000:])
            executable = cache / "debug/Airship"
            timing = APP.parent / ".renders/timings-swift.json"
            timing.parent.mkdir(exist_ok=True)
            preview_home = root / "home"
            preview_home.mkdir()
            env = {**os.environ, "HOME": str(preview_home), "CFFIXED_USER_HOME": str(preview_home),
                   "AIRSHIP_HOME": str(preview_home / ".airship"), "AIRSHIP_PREVIEW": "1"}
            result = subprocess.run([str(executable), str(timing)], env=env, stdin=subprocess.DEVNULL,
                                    capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            print(result.stdout.strip())


if __name__ == "__main__":
    unittest.main()
