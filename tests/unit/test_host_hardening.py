"""Host regressions for preserving operator files and rejecting invalid argv."""
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from airship import errors, paths, store, util
from airship.host import scheduler, tmux


class HostHardening(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.enterContext(mock.patch.dict(os.environ, {"HOME": str(self.root), "AIRSHIP_HOME": str(self.root / "control")}))
        self.enterContext(mock.patch.object(util, "_runner", return_value=util.Proc(0, "", "")))
        self.enterContext(mock.patch.object(scheduler, "backend", return_value="launchd"))
        self.enterContext(mock.patch("airship.host.tmux.Server.running", return_value=False))

    def test_reinstall_does_not_overwrite_edited_service(self):
        command = {60: ["/bin/airship", "tick", "--fast"]}
        path = Path(scheduler.install(command)[0])
        path.write_text("operator edit")
        records = store.read_json(paths.install_file())
        with self.assertRaises(errors.AirshipError):
            scheduler.install(command)
        self.assertEqual(path.read_text(), "operator edit")
        self.assertEqual(store.read_json(paths.install_file()), records)

    def test_install_does_not_replace_unowned_definition_or_symlink(self):
        path = self.root / "Library/LaunchAgents/party.airship.tick-fast.plist"
        path.parent.mkdir(parents=True)
        path.write_text("operator service")
        with self.assertRaises(errors.AirshipError):
            scheduler.install({60: ["/bin/airship", "tick", "--fast"]})
        self.assertEqual(path.read_text(), "operator service")
        path.unlink()
        path.symlink_to(self.root / "missing")
        with self.assertRaises(errors.AirshipError):
            scheduler.install({60: ["/bin/airship", "tick", "--fast"]})
        self.assertTrue(path.is_symlink())

    def test_tmux_environment_rejects_nul_before_starting_server(self):
        server = tmux.Server("airship-test-hardening")
        with mock.patch.object(server, "ensure") as ensure:
            for value in ("nul\0value", 1):
                with self.subTest(value=value), self.assertRaises(errors.AirshipError):
                    server.new_session("sample", ["/bin/true"], cwd=str(self.root), env={"PROBE": value})
            ensure.assert_not_called()
