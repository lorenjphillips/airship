"""Run native protocol regressions with the hermetic suite, even without XCTest."""
from tests import bootstrap  # noqa: F401
from pathlib import Path
import shutil
import os
import sys
import subprocess
import tempfile
import unittest


APP = Path(__file__).resolve().parents[1]


def activity_labels(directory):
    """Use production status labels without pulling SwiftUI rendering into this harness."""
    source = (APP / "Sources/Airship/Activity.swift").read_text()
    labels = source[source.index("enum Activity:"):source.index("    /// The mark's colour")]
    target = Path(directory) / "ActivityLabels.swift"
    target.write_text(labels + "}\n")
    return target


@unittest.skipUnless(shutil.which("swiftc"), "Swift toolchain unavailable")
class NativeProtocolTests(unittest.TestCase):
    def test_swift_protocol_and_process_regressions(self):
        with tempfile.TemporaryDirectory(prefix="airship-swift-") as directory:
            binary = Path(directory) / "protocol-tests"
            sources = [APP / "Sources" / "Airship" / f"{name}.swift"
                       for name in ("Model", "CLI", "Feed")]
            sources.append(activity_labels(directory))
            build = subprocess.run(
                [shutil.which("swiftc"), "-swift-version", "5", *map(str, sources),
                 str(APP / "Tests" / "ProtocolHarness.swift"), "-o", str(binary)],
                stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=20)
            self.assertEqual(build.returncode, 0, build.stdout + build.stderr)
            run = subprocess.run([str(binary)], stdin=subprocess.DEVNULL,
                                 capture_output=True, text=True, timeout=10)
            self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
            self.assertIn("regressions passed", run.stdout)

    @unittest.skipUnless(sys.platform == "darwin", "AppKit is macOS-only")
    def test_idle_notification_persistence(self):
        with tempfile.TemporaryDirectory(prefix="airship-notifications-") as directory:
            binary = Path(directory) / "notification-tests"
            env = {**os.environ, "HOME": directory, "CFFIXED_USER_HOME": directory,
                   "AIRSHIP_HOME": directory + "/airship", "AIRSHIP_TEST_NO_SERVICES": "1"}
            sources = [APP / "Sources/Airship" / f"{name}.swift" for name in ("Model", "Notifier")]
            sources.append(activity_labels(directory))
            build = subprocess.run(
                [shutil.which("swiftc"), "-swift-version", "5", *map(str, sources),
                 str(APP / "Tests/NotificationPersistenceHarness.swift"), "-o", str(binary)],
                env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=25)
            self.assertEqual(build.returncode, 0, build.stdout + build.stderr)
            run = subprocess.run([str(binary), directory + "/ledger.json"], env=env,
                                 stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=10)
            self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
            self.assertIn("persistence regressions passed", run.stdout)

    @unittest.skipUnless(sys.platform == "darwin", "AppKit is macOS-only")
    def test_icons_load_and_stored_choice_survives(self):
        with tempfile.TemporaryDirectory(prefix="airship-icons-") as directory:
            binary = Path(directory) / "icon-tests"
            sources = [APP / "Sources/Airship/DesignSystem" / f"{name}.swift"
                       for name in ("AppIconAssets", "AppIconManager")]
            build = subprocess.run(
                [shutil.which("swiftc"), "-swift-version", "5", *map(str, sources),
                 str(APP / "Tests/IconHarness.swift"), "-o", str(binary)],
                stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30)
            self.assertEqual(build.returncode, 0, build.stdout + build.stderr)
            run = subprocess.run([str(binary)], stdin=subprocess.DEVNULL,
                                 env={**os.environ, "HOME": directory, "CFFIXED_USER_HOME": directory,
                                      "AIRSHIP_HOME": directory + "/.airship",
                                      "AIRSHIP_APP_ICONS": str(APP / "Resources/AppIcons")},
                                 capture_output=True, text=True, timeout=15)
            self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
            self.assertIn("Icon regressions passed", run.stdout)


if __name__ == "__main__":
    unittest.main()
