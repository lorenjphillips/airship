"""Run the production shortcut catalog contract without XCTest or an app process."""
from pathlib import Path
import re
import os
import subprocess
import tempfile
import unittest

APP = Path(__file__).resolve().parents[1]


class ShortcutCatalogTests(unittest.TestCase):
    def test_catalog_contract(self):
        source = APP / "Sources" / "Airship"
        # UI metadata only: the harness compiles and audits the real catalog and chord matcher.
        settings = (source / "SettingsView.swift").read_text()
        panes = re.search(r'static let panes = (\[[^\n]+\])', settings)[1]
        controls = (source / "DesignSystem" / "Tokens.swift").read_text()
        limit = re.search(r'enum ASegmentedLimit\s*\{\s*static let max = (\d+)', controls)[1]
        with tempfile.TemporaryDirectory(prefix="airship-shortcut-catalog-") as tmp:
            tmp = Path(tmp)
            metadata = tmp / "Metadata.swift"
            metadata.write_text(
                f'enum SettingsView {{ static let panes = {panes} }}\n'
                f'enum ASegmentedLimit {{ static let max = {limit} }}\n'
                'enum KeyCap { static func help(_ text: String, _ key: String?) -> String { text } }\n'
            )
            exe = tmp / "shortcuts"
            build = subprocess.run(["lockf", str(Path.home() / "airship-swift.lock"), "nice", "-n", "10", "swiftc", "-swift-version", "5",
                                    str(source / "Shortcuts.swift"), str(metadata), str(APP / "Tests" / "ShortcutHarness.swift"), "-o", str(exe)],
                                   stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=600)
            self.assertEqual(build.returncode, 0, build.stderr)
            run = subprocess.run([str(exe)], stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30)
            self.assertEqual(run.returncode, 0, run.stderr)
            print(run.stdout.splitlines()[0])
            self.assertIn("checks passed", run.stdout)
            if os.environ.get("AIRSHIP_SHORTCUT_INVENTORY"):
                Path(os.environ["AIRSHIP_SHORTCUT_INVENTORY"]).write_text(run.stdout)

    def test_zoom_persistence_and_limits(self):
        with tempfile.TemporaryDirectory(prefix="airship-zoom-contract-") as tmp:
            exe = Path(tmp) / "zoom"
            build = subprocess.run(["lockf", str(Path.home() / "airship-swift.lock"), "nice", "-n", "10", "swiftc", "-swift-version", "5",
                                    str(APP / "Sources/Airship/DesignSystem/Zoom.swift"),
                                    str(APP / "Tests/ZoomHarness.swift"), "-o", str(exe)],
                                   stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=600)
            self.assertEqual(build.returncode, 0, build.stderr)
            env = {**os.environ, "HOME": tmp, "CFFIXED_USER_HOME": tmp}
            run = subprocess.run([str(exe)], env=env, stdin=subprocess.DEVNULL,
                                 capture_output=True, text=True, timeout=30)
            self.assertEqual(run.returncode, 0, run.stderr)
            self.assertIn("zoom checks passed", run.stdout)
            print(run.stdout.strip())


if __name__ == "__main__":
    unittest.main()
