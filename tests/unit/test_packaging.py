import hashlib
import json
import os
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "packaging"))

import build_zipapp  # noqa: E402


class TestZipapp(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        cls.out = Path(cls.tmp.name) / "dist" / "airship.pyz"
        cls.digest = build_zipapp.build(cls.out)

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def run_pyz(self, *args):
        env = {k: v for k, v in os.environ.items() if not k.startswith("AIRSHIP_")}
        env["AIRSHIP_HOME"] = str(Path(self.tmp.name) / "home")
        return subprocess.run([sys.executable, str(self.out), *args], cwd="/", env=env,
                              stdin=subprocess.DEVNULL, capture_output=True, text=True,
                              timeout=30, start_new_session=True)

    def test_reproducible_and_summed(self):
        again = Path(self.tmp.name) / "again" / "airship.pyz"
        self.assertEqual(build_zipapp.build(again), self.digest)
        sums = (self.out.parent / "SHA256SUMS").read_text().split()
        self.assertEqual(sums, [hashlib.sha256(self.out.read_bytes()).hexdigest(), "airship.pyz"])

    def test_contents(self):
        with zipfile.ZipFile(self.out) as zf:
            names = zf.namelist()
        self.assertIn("__main__.py", names)
        self.assertIn("airship/cli/main.py", names)
        self.assertIn("airship/data/schemas/envelope.json", names)
        self.assertIn("airship/data/frameworks/none/framework.json", names)
        self.assertFalse([n for n in names if "__pycache__" in n or n.endswith(".pyc")])

    def test_runs_from_any_cwd(self):
        cp = self.run_pyz("commands", "--json")
        self.assertEqual(cp.returncode, 0, cp.stderr)
        data = json.loads(cp.stdout)["data"]
        self.assertTrue(any(c["path"] == ["answer"] and not c["agent_safe"] for c in data["commands"]))
        cp = self.run_pyz("guide")
        self.assertEqual(cp.returncode, 0, cp.stderr)
        self.assertTrue(cp.stdout.startswith("# airship guide"))
        cp = self.run_pyz("version", "--json")
        self.assertTrue(json.loads(cp.stdout)["data"]["zipapp"])
        cp = self.run_pyz("schema", "status", "--raw")
        self.assertEqual(json.loads(cp.stdout)["$id"], "airship/v1/status")

    def test_version_has_one_source(self):
        sys.path.insert(0, str(ROOT / "packaging"))
        import version as version_tool
        import airship
        self.assertEqual(version_tool.VERSION, airship.VERSION)
        for path, value in version_tool.derived().items():
            with self.subTest(path=str(path)):
                self.assertEqual(value, airship.VERSION)
        self.assertIsNone(version_tool.check_tag("v" + airship.VERSION))
        self.assertIn("does not match", version_tool.check_tag("v0.0.1"))
        self.assertNotIn("dev", airship.VERSION)
        cp = subprocess.run([sys.executable, str(ROOT / "packaging/version.py"), "--check", "v" + airship.VERSION],
                            capture_output=True, text=True, stdin=subprocess.DEVNULL, timeout=30)
        self.assertEqual(cp.returncode, 0, cp.stderr)
        cp = subprocess.run([sys.executable, str(ROOT / "packaging/version.py"), "--check", "v0.0.0"],
                            capture_output=True, text=True, stdin=subprocess.DEVNULL, timeout=30)
        self.assertEqual(cp.returncode, 1)

    def test_release_artifacts_include_the_installer(self):
        out = Path(self.tmp.name) / "release" / "airship.pyz"
        build_zipapp.build(out, with_installer=True)
        self.assertEqual((out.parent / "install.sh").read_bytes(), (ROOT / "install.sh").read_bytes())
        sums = dict(line.split()[::-1] for line in (out.parent / "SHA256SUMS").read_text().splitlines())
        self.assertEqual(set(sums), {"airship.pyz", "install.sh"})
        self.assertEqual(sums["install.sh"], hashlib.sha256((ROOT / "install.sh").read_bytes()).hexdigest())

    def test_version_override_needs_test_mode(self):
        out = Path(self.tmp.name) / "skew" / "airship.pyz"
        env = dict(os.environ)
        env.pop("AIRSHIP_TEST", None)
        cp = subprocess.run([sys.executable, str(ROOT / "packaging" / "build_zipapp.py"), "--out",
                             str(out), "--version-override", "0.9.0"], env=env,
                            capture_output=True, text=True, stdin=subprocess.DEVNULL, timeout=60)
        self.assertNotEqual(cp.returncode, 0)
        env["AIRSHIP_TEST"] = "1"
        cp = subprocess.run([sys.executable, str(ROOT / "packaging" / "build_zipapp.py"), "--out",
                             str(out), "--version-override", "0.9.0"], env=env,
                            capture_output=True, text=True, stdin=subprocess.DEVNULL, timeout=60)
        self.assertEqual(cp.returncode, 0, cp.stderr)
        with zipfile.ZipFile(out) as zf:
            self.assertIn(b'VERSION = "0.9.0"', zf.read("airship/__init__.py"))
