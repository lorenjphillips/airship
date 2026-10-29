"""User-level terminfo installs and removal in throwaway homes."""
import shutil
import subprocess
from pathlib import Path
from unittest import mock

from airship import config, inventory, paths, store
from airship.install import hosts, init, terminfo, uninstall
from tests.unit.test_config_install_config import HomeTest

_RUN = subprocess.run


class TestTerminfo(HomeTest):
    def compile(self, argv, **kwargs):
        if argv[0] != "tic":
            return _RUN(argv, **kwargs)
        self.assertEqual(argv[1:3], ["-x", "-o"])
        self.assertIn("xterm-ghostty|", Path(argv[-1]).read_text())
        dest = Path(argv[3]) / "78/xterm-ghostty"
        dest.parent.mkdir(parents=True)
        dest.write_bytes(b"compiled capabilities")
        return subprocess.CompletedProcess(argv, 0)

    def install(self):
        with mock.patch.object(terminfo.shutil, "which", return_value="tic"), \
                mock.patch.object(terminfo.subprocess, "run", side_effect=self.compile):
            terminfo._install()
        return self.root / ".terminfo/78/xterm-ghostty"

    def test_init_and_worker_init_record_compiled_entry(self):
        for worker in (False, True):
            with self.subTest(worker=worker):
                if worker:
                    config._apply(inventory.host_doc(self.cfg, "desk"))
                    self.ctx.set("cfg", config.load())
                with mock.patch.object(terminfo.shutil, "which", return_value="tic"), \
                        mock.patch.object(terminfo.subprocess, "run", side_effect=self.compile), \
                        mock.patch("airship.framework.loader.extract_builtins", return_value=[]):
                    result = init.init(self.ctx, scheduler=False, host_mode=worker)
                dest = self.root / ".terminfo/78/xterm-ghostty"
                self.assertIn(str(dest), result["files_outside_home"])
                records = store.read_json(paths.install_file())["outside"]
                self.assertEqual(len(records), 1)
                self.assertEqual(records[0]["kind"], "terminfo")
                self.assertTrue(records[0]["digest"].startswith("sha256:"))

    def test_local_deploy_installs_and_uninstall_removes_entry(self):
        with mock.patch.object(hosts, "_archive", return_value=b"archive"), \
                mock.patch.object(config, "_push", return_value={"pushed": [], "stale": []}), \
                mock.patch("airship.framework.loader.sync", return_value={}), \
                mock.patch("airship.framework.loader.extract_builtins", return_value=[]), \
                mock.patch.object(terminfo.shutil, "which", return_value="tic"), \
                mock.patch.object(terminfo.subprocess, "run", side_effect=self.compile):
            hosts.deploy(self.ctx, "desk")
        dest = self.root / ".terminfo/78/xterm-ghostty"
        self.assertTrue(dest.exists())
        with mock.patch("airship.host.tmux.managed", return_value=mock.Mock(socket_path="unused", panes=lambda: [])), \
                mock.patch("airship.host.tmux.watched", return_value=[]), \
                mock.patch("airship.core.units.list_units", return_value=[]), \
                mock.patch.object(uninstall, "_run", return_value=None):
            result = uninstall.uninstall(self.ctx)
        self.assertIn(str(dest), result["removed"])
        self.assertFalse((self.root / ".terminfo").exists())

    def test_rerun_preserves_user_entries_and_edits(self):
        dest = self.install()
        self.install()
        record = store.read_json(paths.install_file())["outside"][0]
        self.assertEqual(len(store.read_json(paths.install_file())["outside"]), 1)
        dest.write_bytes(b"user edit")
        self.install()
        self.assertEqual(dest.read_bytes(), b"user edit")
        self.assertEqual(uninstall._reverse(record, False), (False, "edited"))
        paths.install_file().unlink()
        self.install()
        self.assertFalse(paths.install_file().exists())
        self.assertEqual(dest.read_bytes(), b"user edit")

    def test_symlink_directory_is_preserved(self):
        target = self.root / "user-entries"
        target.mkdir()
        (self.root / ".terminfo").symlink_to(target, target_is_directory=True)
        self.install()
        self.assertEqual(list(target.iterdir()), [])
        self.assertFalse(paths.install_file().exists())

    def test_uninstall_dry_run_preserves_entry_and_other_entries_survive_removal(self):
        dest = self.install()
        record = store.read_json(paths.install_file())["outside"][0]
        self.assertTrue(uninstall._reverse(record, True)[0])
        self.assertTrue(dest.exists())
        other = dest.parent / "other-terminal"
        other.write_bytes(b"user terminal")
        self.assertTrue(uninstall._reverse(record, False)[0])
        self.assertFalse(dest.exists())
        self.assertEqual(other.read_bytes(), b"user terminal")

    def test_missing_or_failing_tic_skips_cleanly(self):
        with mock.patch.object(terminfo.shutil, "which", return_value=None), \
                mock.patch.object(terminfo.subprocess, "run", side_effect=AssertionError("no compiler")):
            terminfo._install()
        for failure in (OSError("missing"), subprocess.TimeoutExpired("tic", 10), subprocess.CompletedProcess([], 1)):
            with self.subTest(failure=failure), mock.patch.object(terminfo.shutil, "which", return_value="tic"), \
                    mock.patch.object(terminfo.subprocess, "run", **({"side_effect": failure} if isinstance(failure, Exception) else {"return_value": failure})):
                terminfo._install()
        self.assertFalse((self.root / ".terminfo").exists())
        self.assertFalse(paths.install_file().exists())

    def test_bundled_source_compiles_with_platform_tic(self):
        if not shutil.which("tic") or not shutil.which("infocmp"):
            self.skipTest("requires tic and infocmp")
        terminfo._install()
        records = store.read_json(paths.install_file())["outside"]
        self.assertTrue(records)
        result = subprocess.run(["infocmp", "-A", str(self.root / ".terminfo"), "xterm-ghostty"],
            stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=5)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("colors#256", result.stdout)
        self.assertIn("xterm-ghostty", result.stdout)
