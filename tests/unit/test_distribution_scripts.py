"""Exercise notarization control flow with a fake Apple tool, never real credentials."""
import base64
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]


@unittest.skipUnless(sys.platform == "darwin" and shutil.which("zsh"), "macOS distribution scripts")
class NotarizationTests(unittest.TestCase):
    def test_acceptance_staples_and_rejection_reports_without_stapling(self):
        with tempfile.TemporaryDirectory(prefix="airship-notary-test-") as directory:
            root = Path(directory)
            bin_dir = root / "bin"
            bin_dir.mkdir()
            fake = bin_dir / "xcrun"
            fake.write_text("#!" + sys.executable + '''
import json, os, sys
with open(os.environ["NOTARY_TEST_TRACE"], "a") as stream:
    stream.write(json.dumps(sys.argv[1:]) + "\\n")
if sys.argv[1:3] == ["notarytool", "submit"]:
    print(json.dumps({"status": os.environ["NOTARY_TEST_RESULT"], "id": "test-submission"}))
    sys.exit(0 if os.environ["NOTARY_TEST_RESULT"] == "Accepted" else 1)
''')
            fake.chmod(0o700)
            target = root / "fixture.dmg"
            target.touch()
            for result in ("Accepted", "Invalid"):
                trace = root / (result + ".jsonl")
                env = {**os.environ, "PATH": str(bin_dir) + ":/usr/bin:/bin", "TMPDIR": str(root),
                       "NOTARY_KEY_ID": "test-key", "NOTARY_ISSUER_ID": "test-issuer",
                       "NOTARY_KEY_P8_BASE64": base64.b64encode(b"test-only-key").decode(),
                       "NOTARY_TEST_TRACE": str(trace), "NOTARY_TEST_RESULT": result}
                cp = subprocess.run(["/bin/zsh", str(ROOT / "app/dist/notarize.sh"), str(target)],
                                    env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True,
                                    timeout=15, start_new_session=True)
                calls = [json.loads(row) for row in trace.read_text().splitlines()]
                with self.subTest(result=result):
                    self.assertEqual(cp.returncode, 0 if result == "Accepted" else 1, cp.stderr)
                    self.assertEqual(calls[0][:2], ["notarytool", "submit"])
                    if result == "Accepted":
                        self.assertEqual([call[:2] for call in calls[1:]],
                                         [["stapler", "staple"], ["stapler", "validate"]])
                    else:
                        self.assertEqual(calls[1][:3], ["notarytool", "log", "test-submission"])
                        self.assertIn("Invalid", cp.stderr)
                        self.assertFalse(any(call[0] == "stapler" for call in calls))
                    self.assertFalse(list(root.glob("airship-notarize.*")), "temporary key was retained")
