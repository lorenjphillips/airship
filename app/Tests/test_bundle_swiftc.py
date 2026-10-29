"""Headless compiler check for resource accessors reached through path aliases."""
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import tempfile
import unittest


@unittest.skipUnless(sys.platform == "darwin" and shutil.which("xcrun"), "needs macOS Swift")
class BundleCompilerTests(unittest.TestCase):
    def test_aliased_accessor_survives_relocation(self):
        wrapper = Path(__file__).resolve().parents[1] / "Tools/bundle-swiftc.py"
        compiler = subprocess.check_output(["xcrun", "--find", "swiftc"], text=True).strip()
        original = (
            'import Foundation\n'
            '@main struct Probe { static func main() { '
            'print(Bundle.main.bundleURL.appendingPathComponent("assets").path) } }\n'
        )
        with tempfile.TemporaryDirectory(prefix="airship-overlay-") as temporary:
            root = Path(temporary)
            real = root / "real"
            real.mkdir()
            alias = root / "alias"
            alias.symlink_to(real, target_is_directory=True)
            source = alias / "resource_bundle_accessor.swift"
            source.write_text(original)
            for response_file in (False, True):
                with self.subTest(response_file=response_file):
                    bundle = real / "Probe.app"
                    executable = bundle / "Contents/MacOS/Probe"
                    executable.parent.mkdir(parents=True)
                    (bundle / "Contents/Resources").mkdir()
                    arguments = [str(source)]
                    if response_file:
                        response = alias / "sources"
                        response.write_text(shlex.quote(str(source)))
                        arguments = ["@" + str(response)]
                    subprocess.run(
                        [sys.executable, str(wrapper), "-parse-as-library", *arguments,
                         "-o", str(executable)],
                        env=dict(os.environ, AIRSHIP_REAL_SWIFTC=compiler),
                        check=True, capture_output=True, timeout=60,
                    )
                    relocated = root / "Relocated.app"
                    bundle.rename(relocated)
                    output = subprocess.check_output(
                        [str(relocated / "Contents/MacOS/Probe")], text=True, timeout=10,
                    ).strip()
                    self.assertEqual(Path(output).resolve(),
                                     (relocated / "Contents/Resources/assets").resolve())
                    self.assertEqual(source.read_text(), original)
                    shutil.rmtree(relocated)


if __name__ == "__main__":
    unittest.main()
