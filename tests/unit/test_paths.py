import os
import stat
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from airship import paths
from airship.errors import AirshipError


class TestPaths(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.env = mock.patch.dict(os.environ, {"AIRSHIP_HOME": self.tmp.name + "/home"})
        self.env.start()

    def tearDown(self):
        self.env.stop()
        self.tmp.cleanup()

    def test_home_from_env_and_default(self):
        self.assertEqual(paths.home(), Path(self.tmp.name) / "home")
        with mock.patch.dict(os.environ, {}, clear=False):
            os.environ.pop("AIRSHIP_HOME")
            self.assertEqual(paths.home(), Path.home() / ".airship")

    def test_layout_paths(self):
        h = paths.home()
        self.assertEqual(paths.config_file(), h / "config.json")
        self.assertEqual(paths.unit_dir("planner"), h / "units" / "planner")
        self.assertEqual(paths.unit_state("planner"), h / "state" / "planner.json")
        self.assertEqual(paths.zipapp(), h / "lib" / "airship.pyz")
        self.assertEqual(paths.bin_wrapper(), h / "bin" / "airship")
        self.assertEqual(paths.builtin_frameworks_dir(), h / "lib" / "frameworks")
        self.assertEqual(paths.decision_file("d-7f3a2c91be04"), h / "decisions" / "d-7f3a2c91be04.json")
        self.assertEqual(paths.move_file("mv-20300101T101500-fix-login-a3f9", ".src.json").name,
                         "mv-20300101T101500-fix-login-a3f9.src.json")

    def test_names_are_validated(self):
        for bad in ("../x", "a/b", "", "-x", "x" * 41):
            with self.assertRaises(AirshipError):
                paths.unit_dir(bad)
        with self.assertRaises(AirshipError):
            paths.decision_file("d-123")
        with self.assertRaises(AirshipError):
            paths.move_file("mv-20300101T101500-x-a3f9", "/../../etc")

    def test_ensure_layout(self):
        root = paths.ensure_layout()
        self.assertEqual(stat.S_IMODE(root.stat().st_mode), 0o700)
        for d in ("state", "units", "decisions", "moves/retained", "logs", "frameworks/.synced"):
            self.assertTrue((root / d).is_dir(), d)
        paths.ensure_layout()  # idempotent

    def test_self_argv_from_source(self):
        argv = paths.self_argv()
        self.assertEqual(argv[0], sys.executable)
        self.assertTrue(argv[1].endswith(os.path.join("airship", "__main__.py")))
        self.assertIsNone(paths.running_zipapp())
