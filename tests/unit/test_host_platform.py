import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from airship import paths, util
from airship.host import platform


class PlatformTests(unittest.TestCase):
    def test_os_names(self):
        for native, expected in (("darwin", "macos"), ("linux", "linux"), ("linux2", "linux"), ("other", "other")):
            with mock.patch.object(platform.sys, "platform", native):
                self.assertEqual(platform.os_name(), expected)

    def test_path_precedence_expansion_and_idempotence(self):
        with tempfile.TemporaryDirectory(prefix="airship-env-") as tmp, mock.patch.dict(os.environ, {"HOME": tmp, "AIRSHIP_HOME": tmp + "/state", "PATH": "/bin:/custom:/bin"}):
            cfg = {"self": "local", "hosts": {"local": {"extra_path": ["~/custom-tools", "/custom"]}}}
            platform.setup_env(cfg)
            entries = os.environ["PATH"].split(os.pathsep)
            self.assertEqual(entries[:2], [tmp + "/custom-tools", "/custom"])
            self.assertIn(str(paths.home() / "bin"), entries)
            self.assertEqual(len(entries), len(set(entries)))
            first = os.environ["PATH"]
            platform.setup_env(cfg)
            self.assertEqual(os.environ["PATH"], first)

    def test_mac_memory_and_metrics(self):
        def run(argv, **kwargs):
            if argv[0] == "memory_pressure":
                return util.Proc(0, "System-wide memory free percentage: 42.5%\n", "")
            return util.Proc(0, str(16 * 2**30) if argv[-1] == "hw.memsize" else "Example CPU", "")
        with mock.patch.object(platform, "os_name", return_value="macos"), mock.patch.object(util, "_runner", side_effect=run), mock.patch.object(platform, "_chip", None), mock.patch.object(os, "cpu_count", return_value=8), mock.patch.object(os, "getloadavg", return_value=(1.25, 1, 1)):
            self.assertEqual(platform.mem_free_pct(), 42.5)
            metrics = platform.metrics()
            self.assertEqual(metrics["mem_gb"], 16)
            self.assertEqual(metrics["cpus"], 8)
            self.assertEqual(metrics["load1"], 1.25)
            self.assertEqual(metrics["chip"], "Example CPU")
        with mock.patch.object(platform, "os_name", return_value="macos"), mock.patch.object(util, "_runner", return_value=util.Proc(1, "", "unavailable")):
            self.assertIsNone(platform.mem_free_pct())

    def test_linux_memory_available_not_just_free(self):
        text = "MemTotal: 10000 kB\nMemFree: 1000 kB\nMemAvailable: 4500 kB\nMalformed:\n"
        with mock.patch("builtins.open", mock.mock_open(read_data=text)), mock.patch.object(platform, "os_name", return_value="linux"):
            self.assertEqual(platform._meminfo()["MemTotal"], 10000 * 1024)
            self.assertEqual(platform.mem_free_pct(), 45.0)
        with mock.patch.object(platform, "_meminfo", return_value={}):
            with mock.patch.object(platform, "os_name", return_value="linux"):
                self.assertIsNone(platform.mem_free_pct())

    def test_disk_missing_descendant_and_case_probe_cleanup(self):
        with tempfile.TemporaryDirectory(prefix="airship-fs-") as tmp:
            self.assertEqual(platform.disk_free_gb(tmp), platform.disk_free_gb(tmp + "/not/created"))
            before = list(Path(tmp).iterdir())
            self.assertIsInstance(platform.case_insensitive(tmp), bool)
            self.assertEqual(list(Path(tmp).iterdir()), before)
        with mock.patch.object(platform.shutil, "disk_usage", side_effect=OSError):
            self.assertIsNone(platform.disk_free_gb("/unavailable"))

    def test_shell_commands_and_python_check(self):
        with mock.patch.object(platform, "login_shell", return_value="/bin/zsh"):
            self.assertEqual(platform.shell_command("echo hello"), ["/bin/zsh", "-l", "-c", "echo hello"])
            self.assertEqual(platform.shell_command("echo hello", login=False), ["/bin/zsh", "-c", "echo hello"])
        with mock.patch.object(platform, "login_shell", return_value="/bin/tcsh"):
            self.assertEqual(platform.shell_command("echo hello"), ["/bin/tcsh", "-c", "echo hello"])
        self.assertTrue(platform.login_shell().startswith("/"))
        self.assertEqual(platform.python_status().level, "pass")
        with mock.patch.object(platform.sys, "version_info", (3, 11, 9)):
            self.assertEqual(platform.python_status().level, "fail")
        with mock.patch.object(platform.sys, "executable", "relative-python"):
            self.assertEqual(platform.python_status().level, "fail")
