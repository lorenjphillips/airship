"""The final guard observes integrations, without attributing background writers."""
from pathlib import Path
import tempfile
import os
import subprocess
import json
import sys
import unittest
from unittest import mock

from tests import bootstrap


class SnapshotScope(unittest.TestCase):
    def test_global_config_background_writes_do_not_mask_write_protection(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            watched = tuple(root / p.relative_to(bootstrap.ORIGINAL_HOME) for p in bootstrap.WATCHED)
            config = root / ".claude.json"
            with mock.patch.object(bootstrap, "WATCHED", watched), \
                    mock.patch.object(bootstrap, "ORIGINAL_SOCKET_DIR", root / "tmux"):
                before = bootstrap.snapshot()
                config.write_text('{"counter": 1}')
                self.assertEqual(bootstrap.snapshot(), before)
                config.write_text('{"counter": 2}')
                self.assertEqual(bootstrap.snapshot(), before)
            # Independent changes are ignored; attempted test writes still fail
            # before open() can truncate a config. No real config is read.
            with mock.patch.object(bootstrap, "PROTECTED", (config,)):
                with self.assertRaises(AssertionError):
                    config.write_text("forbidden")
            self.assertEqual(config.read_text(), '{"counter": 2}')

    def test_unrelated_journals_and_sync_do_not_affect_snapshot(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            skills = root / ".claude/skills"
            skills.mkdir(parents=True)
            sockets = root / "tmux"
            sockets.mkdir()
            with mock.patch.object(bootstrap, "WATCHED", (skills / "airship",)), mock.patch.object(bootstrap, "ORIGINAL_SOCKET_DIR", sockets):
                before = bootstrap.snapshot()
                (root / ".claude/git-synced").mkdir()
                (root / ".claude/git-synced/config").write_text("updated")
                (skills / "synced").mkdir()
                (skills / "synced/manifest.json").write_text("background sync")
                (sockets / "unrelated").touch()
                self.assertEqual(bootstrap.snapshot(), before)
                (skills / "airship").write_text("modified")
                self.assertNotEqual(bootstrap.snapshot(), before)

    def test_new_and_removed_airship_sockets_are_detected(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with mock.patch.object(bootstrap, "WATCHED", ()), mock.patch.object(bootstrap, "ORIGINAL_SOCKET_DIR", root):
                before = bootstrap.snapshot()
                socket = root / "airship-test"
                socket.touch()
                self.assertNotEqual(bootstrap.snapshot(), before)
                socket.unlink()
                self.assertEqual(bootstrap.snapshot(), before)


class NativeCommandGuard(unittest.TestCase):
    def test_cli_refuses_service_install_even_without_python_audit_hooks(self):
        # -I bypasses sitecustomize: the application guard must refuse BEFORE
        # writing definitions or calling any native manager, on either platform.
        repo = Path(__file__).resolve().parents[1]
        code = "import sys; sys.path.insert(0, sys.argv.pop(1)); from airship.cli.main import main; sys.exit(main(sys.argv[1:]))"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            env = {**os.environ, "HOME": str(root), "AIRSHIP_HOME": str(root / ".airship"),
                   "AIRSHIP_TMUX_SOCKET": "airship-guard-test", "TMUX_TMPDIR": str(root),
                   "TMUX": "", "TMUX_PANE": "",
                   "AIRSHIP_TEST": "0", "AIRSHIP_TEST_NO_SERVICES": "1"}
            for argv in (["init", "--scheduler"], ["server", "rehost", "launchd"],
                         ["server", "rehost", "systemd"], ["server", "rehost", "app"]):
                with self.subTest(argv=argv):
                    cp = subprocess.run([sys.executable, "-I", "-c", code, str(repo), *argv, "--json"],
                                        env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=10)
                    self.assertEqual(cp.returncode, 6, cp.stderr)
                    error = json.loads(cp.stdout)["error"]
                    self.assertEqual(error["code"], "requirement_missing")
                    self.assertIn("test mode", error["message"])
            self.assertFalse((root / ".airship/install.json").exists())
            self.assertFalse((root / "Library/LaunchAgents").exists())
            self.assertFalse((root / ".config/systemd/user").exists())

    def test_scheduler_backends_refuse_before_writes_or_subprocesses(self):
        from airship import errors, util
        from airship.host import scheduler
        # A mock util.run is a trap, not an injected util runner.
        with mock.patch.object(util, "run", side_effect=AssertionError("native manager reached")):
            for kind in scheduler.BACKENDS:
                with self.subTest(kind=kind), mock.patch.object(scheduler, "backend", return_value=kind):
                    with self.assertRaises(errors.AirshipError) as caught:
                        scheduler.install({60: ["/bin/airship", "tick"]})
                    self.assertEqual(caught.exception.code, "requirement_missing")

    def test_real_service_mutation_is_refused(self):
        # Refused before execution, including on systems without launchctl.
        with self.assertRaises(FileNotFoundError):
            subprocess.run(["/bin/launchctl", "bootstrap", "gui/test", "missing"],
                           stdin=subprocess.DEVNULL, capture_output=True, timeout=2)

    def test_disposable_scheduler_fake_is_allowed(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "launchctl"
            path.write_text("#!/bin/sh\nexit 0\n")
            path.chmod(0o700)
            cp = subprocess.run([str(path), "bootstrap", "fake", "missing"],
                                stdin=subprocess.DEVNULL, capture_output=True, timeout=5)
            self.assertEqual(cp.returncode, 0, cp.stderr)
