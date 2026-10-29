import argparse
import os
import plistlib
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from airship import errors, paths, store, util
from airship.context import Ctx
from airship.host import scheduler, server, tmux
from tests.fakes import FakeClock


class HostingTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="airship-hosting-")
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        patch = mock.patch.dict(os.environ, {"HOME": str(self.root / "user"), "AIRSHIP_HOME": str(self.root / "home"), "TMUX": ""})
        patch.start()
        self.addCleanup(patch.stop)
        self.s = tmux.Server("airship-test-hosting")
        patch = mock.patch.object(tmux, "managed", return_value=self.s)
        patch.start()
        self.addCleanup(patch.stop)
        self.calls = []
        self.running = False
        self.pid = 12345
        patch = mock.patch.object(util, "_runner", self.run_command)
        patch.start()
        self.addCleanup(patch.stop)
        prev = util.set_clock(FakeClock())
        self.addCleanup(util.set_clock, prev)

    def run_command(self, argv, **kwargs):
        self.calls.append((argv, kwargs))
        if argv[0] == "tmux":
            if "-V" in argv:
                return util.Proc(0, "tmux 3.5\n", "")
            if "list-sessions" in argv:
                return util.Proc(1, "", "no sessions" if self.running else "no server running")
            if "#{pid}" in argv:
                return util.Proc(0, str(self.pid) + "\n", "")
        if argv[:2] == ["launchctl", "print"]:
            return util.Proc(1, "", "not registered")
        if "kickstart" in argv or (argv[:2] == ["systemctl", "--user"] and "start" in argv):
            self.running = True
        return util.Proc(0, "", "")

    def test_cli_ensure_detaches_once_and_sets_options(self):
        def spawn(argv, log_path, **kwargs):
            self.calls.append((argv, {"log": str(log_path), **kwargs}))
            self.running = True
            return self.pid
        with mock.patch.object(util, "spawn_detached", side_effect=spawn) as spawn_mock:
            st = server.ensure()
            self.assertEqual(st["pid"], self.pid)
            self.assertEqual(st["hosted_by"], "cli")
            server.ensure()
            self.assertEqual(spawn_mock.call_count, 1)
        for name in ("history-limit", "window-size", "aggressive-resize", "allow-passthrough", "set-clipboard"):
            self.assertEqual(sum("set-option" in a and name in a for a, _ in self.calls), 1)
        self.assertTrue(any("terminal-features" in a and "-as" in a for a, _ in self.calls))

    def test_service_timeout_never_falls_back_to_cli(self):
        with mock.patch.object(server.platform, "os_name", return_value="macos"):
            server.rehost("launchd")
        def failed(argv, **kwargs):
            if argv[0] == "tmux" and "-V" in argv:
                return util.Proc(0, "tmux 3.5\n", "")
            if argv[0] == "tmux":
                return util.Proc(1, "", "no server running")
            return util.Proc(0, "", "")
        with mock.patch.object(util, "_runner", side_effect=failed), mock.patch.object(util, "spawn_detached") as spawn:
            with self.assertRaises(errors.AirshipError) as cm:
                server.ensure()
            self.assertEqual(cm.exception.code, "timeout")
            spawn.assert_not_called()
        log = paths.log_file("tmux-server.log")
        log.parent.mkdir(parents=True, exist_ok=True)
        log.write_text("starting\nerror connecting to /very/long/socket (File name too long)\n\n")
        with mock.patch.object(util, "_runner", side_effect=failed), mock.patch.object(util, "spawn_detached"):
            with self.assertRaises(errors.AirshipError) as cm:
                server.ensure()
        self.assertIn("File name too long", cm.exception.message)
        self.assertEqual(cm.exception.details["last_log_line"], "error connecting to /very/long/socket (File name too long)")

    def test_app_bundle_lookup_accepts_explicit_paths_outside_mounted_images(self):
        bundle = self.root / "Elsewhere/Airship.app"
        (bundle / "Contents/MacOS").mkdir(parents=True)
        exe = bundle / "Contents/MacOS/Airship"
        exe.write_text("#!/bin/sh\n")
        exe.chmod(0o755)
        (bundle / "Contents/Info.plist").write_bytes(plistlib.dumps({"CFBundleIdentifier": "party.airship.app"}))
        self.assertEqual(server._app(str(bundle)), (str(exe), "party.airship.app.tmux"))
        with self.assertRaises(errors.AirshipError) as cm:
            server._app(str(self.root / "Elsewhere"))
        self.assertEqual(cm.exception.code, "invalid_value")
        with self.assertRaises(errors.AirshipError) as cm:
            server._app()
        self.assertEqual(cm.exception.code, "requirement_missing")
        self.assertIn("/Applications", cm.exception.hint)
        with mock.patch.object(Path, "resolve", return_value=Path("/Volumes/Airship/Airship.app")):
            with self.assertRaises(errors.AirshipError) as cm:
                server._app(str(bundle))
        self.assertEqual(cm.exception.code, "requirement_missing")
        self.assertIn("Applications", cm.exception.message)
        self.assertEqual(server.TMUX_SERVICE_LABEL, "party.airship.tmux")
        self.assertEqual(server.APP_BUNDLE_ID, "party.airship.app")
        with self.assertRaises(errors.AirshipError):
            server.cmd_server_rehost(None, argparse.Namespace(owner="launchd", app="/x.app"))

    def test_rehost_live_is_deferred_and_no_restart(self):
        self.running = True
        server._save(self.s, hosted_by="cli", pid=self.pid)
        with mock.patch.object(server.platform, "os_name", return_value="macos"):
            st = server.rehost("launchd")
            self.assertTrue(st["rehost_pending"])
            self.assertEqual(st["hosted_by"], "cli")
            self.assertEqual(st["service"], "party.airship.tmux")
            st = server.rehost("launchd")
            self.assertTrue(st["rehost_pending"])
        self.assertFalse(any(a[0] in ("launchctl", "systemctl") for a, _ in self.calls))
        entry = server._service(self.s)
        self.assertIn(entry["path"], st["files_outside_home"])
        data = plistlib.loads(Path(entry["path"]).read_bytes())
        self.assertIn("-D", data["ProgramArguments"])
        self.assertTrue(data["KeepAlive"])
        self.running = False
        self.pid += 1
        st = server.ensure()
        self.assertEqual(st["hosted_by"], "launchd")
        self.assertFalse(st["rehost_pending"])
        self.assertTrue(any(a[:2] == ["launchctl", "bootout"] for a, _ in self.calls))
        self.assertTrue(any(a[:2] == ["launchctl", "kickstart"] for a, _ in self.calls))

    def test_switch_owner_retires_previous_service_until_server_stops(self):
        with mock.patch.object(server.platform, "os_name", return_value="macos"):
            server.rehost("launchd")
        server.ensure()
        self.calls.clear()
        st = server.rehost("cli")
        self.assertTrue(st["rehost_pending"])
        self.assertIsNone(st["service"])
        self.assertTrue(scheduler._records()[0]["retired"])
        self.assertFalse(any(a[0] == "launchctl" for a, _ in self.calls))
        self.running = False
        with mock.patch.object(util, "spawn_detached", side_effect=lambda *a, **k: setattr(self, "running", True) or 123):
            self.assertEqual(server.ensure()["hosted_by"], "cli")
        self.assertEqual(scheduler._records(), [])
        self.assertTrue(any(a[:2] == ["launchctl", "bootout"] for a, _ in self.calls))

    def test_systemd_definition_start_and_no_live_reload(self):
        with mock.patch.object(scheduler, "backend", return_value="systemd"):
            server.rehost("systemd")
        entry = server._service(self.s)
        text = Path(entry["path"]).read_text()
        self.assertIn("Restart=always", text)
        self.assertIn("airship-test-hosting", text)
        self.assertIn('"-D"', text)
        st = server.ensure()
        self.assertEqual(st["hosted_by"], "systemd")
        self.calls.clear()
        with mock.patch.object(scheduler, "backend", return_value="systemd"):
            self.assertFalse(server.rehost("systemd")["rehost_pending"])
        self.assertFalse(any(a[0] == "systemctl" for a, _ in self.calls))

    def test_missing_tmux_and_incompatible_host_refused(self):
        with mock.patch.object(tmux, "version", return_value=None), mock.patch.object(util, "spawn_detached") as spawn:
            with self.assertRaises(errors.AirshipError) as cm:
                server.ensure()
            self.assertEqual(cm.exception.code, "requirement_missing")
            spawn.assert_not_called()
        with mock.patch.object(server.platform, "os_name", return_value="linux"):
            with self.assertRaises(errors.AirshipError):
                server.rehost("launchd")
        with self.assertRaises(errors.AirshipError):
            server.rehost("unknown")

    def test_app_definition_uses_child_host_helper(self):
        with mock.patch.object(server.platform, "os_name", return_value="macos"), mock.patch.object(server, "_app", return_value=("/Applications/Airship.app/Contents/MacOS/Airship", "party.airship.app.tmux")):
            st = server.rehost("app")
        self.assertEqual(st["hosted_by"], "app")
        entry = server._service(self.s)
        self.assertIn(entry["path"], st["files_outside_home"])
        data = plistlib.loads(Path(entry["path"]).read_bytes())
        self.assertEqual(data["ProgramArguments"], ["/Applications/Airship.app/Contents/MacOS/Airship", "--tmux-server"])
        self.assertEqual(data["EnvironmentVariables"]["AIRSHIP_HOME"], str(paths.home()))
        self.assertEqual(data["EnvironmentVariables"]["AIRSHIP_TMUX_SOCKET"], self.s.name)
        self.assertEqual(data["StandardOutPath"], str(Path.home() / "Library/Logs/Airship/tmux-server.log"))

    def test_handlers_and_status_shapes(self):
        with mock.patch.object(tmux, "watched", return_value=[]):
            result = server.cmd_server_status(Ctx(cfg=object()), argparse.Namespace())
        self.assertEqual(set(result), {"version", "server", "watched"})
        self.assertEqual(set(result["server"]), {"socket", "running", "pid", "hosted_by", "service", "rehost_pending", "services_pending"})

    def test_rehost_preserves_live_legacy_tmux_service(self):
        label = scheduler.platform.LEGACY_BUNDLE_PREFIXES[0] + ".tmux"
        path = self.root / "user/Library/LaunchAgents" / (label + ".plist")
        path.parent.mkdir(parents=True)
        path.write_bytes(plistlib.dumps({"Label": label, "ProgramArguments": ["/bin/tmux", "-D"]}))
        scheduler._record({"kind": "launchd", "purpose": "tmux", "owner": "launchd",
                           "socket": self.s.socket_path, "path": str(path), "label": label,
                           "digest": util.sha256_file(path)})
        stray = path.with_name(scheduler.platform.LEGACY_BUNDLE_PREFIXES[0] + ".tick.plist")
        stray.write_bytes(plistlib.dumps({"Label": stray.stem, "ProgramArguments": ["/bin/airship", "tick"]}))
        self.running = True
        server._save(self.s, hosted_by="launchd", pid=self.pid)
        with mock.patch.object(server.platform, "os_name", return_value="macos"):
            st = server.rehost("launchd")
        self.assertTrue(path.exists())
        self.assertTrue(stray.exists())
        self.assertTrue(st["services_pending"])
        self.assertTrue(st["rehost_pending"])
        self.assertFalse(any(a[0] == "launchctl" for a, _ in self.calls))
        self.running = False
        server.ensure()
        self.assertFalse(path.exists())
        self.running = False
        scheduler.migrate_labels()
        self.assertFalse(stray.exists())
        self.assertFalse(server.status()["services_pending"])
        with mock.patch.object(server, "ensure", return_value={"running": True}):
            self.assertTrue(server.cmd_server_ensure(None, None)["running"])
        with mock.patch.object(server, "rehost", return_value={"hosted_by": "cli"}) as rehost:
            server.cmd_server_rehost(None, argparse.Namespace(owner="cli"))
            rehost.assert_called_once_with("cli", None)

    def test_autorestarted_service_is_recognized_and_configured_once(self):
        with mock.patch.object(scheduler, "backend", return_value="systemd"):
            server.rehost("systemd")
        self.running = True
        with mock.patch.object(server, "_service_owns", return_value=True):
            self.assertEqual(server.status()["hosted_by"], "systemd")
            server.ensure()
            server.ensure()
        self.assertEqual(sum("history-limit" in a and "set-option" in a for a, _ in self.calls), 1)
        self.pid += 1
        with mock.patch.object(server, "_service_owns", return_value=True):
            self.assertEqual(server.status()["hosted_by"], "systemd")
            server.ensure()
        self.assertEqual(sum("history-limit" in a and "set-option" in a for a, _ in self.calls), 2)
        # A running server configured by an older revision is configured again, once.
        server._save(server.tmux.managed(), configured_rev=server.CONFIG_REV - 1)
        with mock.patch.object(server, "_service_owns", return_value=True):
            server.ensure()
            server.ensure()
        self.assertEqual(sum("history-limit" in a and "set-option" in a for a, _ in self.calls), 3)
        for opt, value in (("status", "off"), ("mouse", "on"), ("escape-time", "10")):
            self.assertTrue(any(a[-2:] == [opt, value] for a, _ in self.calls if "set-option" in a), opt)

    def test_service_pid_and_app_parent_attribution(self):
        entries = [("systemd", "airship-tmux"), ("launchd", "party.airship.app.tmux")]
        for kind, label in entries:
            response = "4321\n" if kind == "systemd" else "service = {\n pid = 4321\n}\n"
            with mock.patch.object(util, "_runner", return_value=util.Proc(0, response, "")), mock.patch.object(server.procs, "proc_table", return_value=[{"pid": 5678, "ppid": 4321}, {"pid": 4321, "ppid": 1}]):
                self.assertTrue(server._service_owns({"kind": kind, "label": label}, 4321))
                self.assertTrue(server._service_owns({"kind": kind, "label": label}, 5678))
                self.assertFalse(server._service_owns({"kind": kind, "label": label}, 9999))

    def test_changed_definition_stays_pending_across_repeated_rehost(self):
        with mock.patch.object(server.platform, "os_name", return_value="macos"):
            server.rehost("launchd")
        server.ensure()
        with mock.patch.object(server.platform, "os_name", return_value="macos"), mock.patch.object(server.platform, "base_path", return_value="/new/path"):
            self.assertTrue(server.rehost("launchd")["rehost_pending"])
            self.assertTrue(server.rehost("launchd")["rehost_pending"])
        self.assertFalse(any(a[0] == "launchctl" and "bootout" in a for a, _ in self.calls))
