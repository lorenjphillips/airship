"""Always-on Mac advice with simulated, read-only probes and isolated state."""
import plistlib
from types import SimpleNamespace
from unittest import mock

from airship import store, util
from airship.host import platform
from airship.install import doctor, hosts
from airship.model import Check
from airship import paths
from tests.unit.test_config_install_config import HomeTest


class TestMacPower(HomeTest):
    def setUp(self):
        super().setUp()
        store.write_json(paths.install_file(), {"initialized": True})
        self.outputs = {
            ("pmset", "-g", "batt"): util.Proc(0, "Now drawing from 'AC Power'\n", ""),
            ("pmset", "-g"): util.Proc(0, "System-wide power settings:\nCurrently in use:\n"
                                      " displaysleep 10\n sleep 0 (sleep prevented by a process)\n"
                                      " autorestart 1\n womp 1\n", ""),
            ("fdesetup", "status"): util.Proc(0, "FileVault is Off.\n", ""),
            ("defaults", "export", "/Library/Preferences/com.apple.loginwindow", "-"):
                util.Proc(0, plistlib.dumps({"autoLoginUser": "operator"}).decode(), ""),
        }
        self.calls = []
        for patch in (
            mock.patch.object(platform, "os_name", return_value="macos"),
            mock.patch.object(platform.pwd, "getpwuid", return_value=SimpleNamespace(pw_name="operator")),
            mock.patch.object(platform, "python_status", return_value=Check("python", "pass", "Python")),
            mock.patch("airship.host.tmux.version", return_value=(3, 5)),
            mock.patch("airship.host.tmux.Server.running", return_value=False),
            mock.patch("airship.host.scheduler.status", return_value={"backend": "launchd", "installed": True}),
            mock.patch("airship.runtimes.names", return_value=[]),
            mock.patch.object(util, "_runner", side_effect=self._run),
        ):
            patch.start()
            self.addCleanup(patch.stop)

    def _run(self, argv, **kwargs):
        self.calls.append(tuple(argv))
        self.assertEqual(kwargs["timeout"], 5)
        self.assertIsNone(kwargs["input"])
        return self.outputs[tuple(argv)]

    def _rows(self):
        return {c.id: c for c in doctor.doctor(self.ctx).checks
                if c.id.startswith("power.") or c.id == "scheduler.login"}

    def _not_ready(self):
        self.outputs[("pmset", "-g")] = util.Proc(0, " sleep 10\n autorestart 0\n womp 0\n", "")
        self.outputs[("fdesetup", "status")] = util.Proc(0, "FileVault is On.\n", "")
        self._login_prefs({})

    def _login_prefs(self, prefs):
        self.outputs[("defaults", "export", "/Library/Preferences/com.apple.loginwindow", "-")] = \
            util.Proc(0, plistlib.dumps(prefs).decode(), "")

    def test_runtime_login_uses_fresh_session_status_instead_of_cached_success(self):
        runtime = SimpleNamespace(check=lambda: SimpleNamespace(installed=True, version="1.0", path="/example/runtime", logged_in=True, remedy=None),
                                  caps=SimpleNamespace(hooks=False), sign_in_status=mock.Mock(return_value=False))
        with mock.patch("airship.runtimes.names", return_value=["example"]), mock.patch("airship.runtimes.get", return_value=runtime):
            report = doctor.doctor(self.ctx)
        row = next(check for check in report.checks if check.id == "runtime.example.login")
        self.assertEqual(row.level, "fail")
        self.assertEqual(row.detail, "not logged in (shell context; no managed tmux server is running)")
        self.assertEqual(row.remedy, "airship runtimes sign-in example --host desk")
        runtime.sign_in_status.assert_called_once_with()

    def test_desktop_ready_all_pass_without_remedies(self):
        rows = self._rows()
        self.assertEqual(set(rows), {"power.sleep", "power.autorestart", "power.womp",
                                    "power.filevault", "scheduler.login"})
        self.assertTrue(all(c.level == "pass" and c.remedy is None for c in rows.values()))
        self.assertEqual(rows["power.sleep"].detail, "sleep: 0")
        self.assertEqual(rows["scheduler.login"].title, "Logs in automatically after restart")
        self.assertEqual(self.calls, list(self.outputs))
        self.assertEqual(doctor.doctor(self.ctx).verdict, "ok")

    def test_desktop_advice_levels_details_and_exact_remedies(self):
        self._not_ready()
        rows = self._rows()
        self.assertEqual({key: c.level for key, c in rows.items()}, {
            "power.sleep": "warn", "power.autorestart": "warn", "power.womp": "info",
            "power.filevault": "warn", "scheduler.login": "warn"})
        self.assertEqual({key: c.remedy for key, c in rows.items()}, {
            "power.sleep": "sudo pmset -a sleep 0",
            "power.autorestart": "sudo pmset -a autorestart 1",
            "power.womp": "sudo pmset -a womp 1",
            "power.filevault": "unlock it after each restart (for example over Screen Sharing), or turn FileVault off with sudo fdesetup disable if you accept the risk",
            "scheduler.login": "turn on automatic login in System Settings → Users & Groups, or log in after each restart (FileVault prevents automatic login)",
        })
        self.assertIn("FileVault unlock screen", rows["power.filevault"].detail)
        self.assertIn("airship can't restart work", rows["power.filevault"].detail)
        self.assertIn("until this user logs in", rows["scheduler.login"].detail)
        self.assertEqual(rows["scheduler.login"].title, "Doesn't log in automatically after restart")
        self.assertEqual(rows["power.sleep"].title, "Sleeps when idle")
        self.assertEqual(rows["power.autorestart"].title, "Doesn't restart after power loss")
        self.assertEqual(rows["power.womp"].title, "Doesn't wake for network access")
        self.assertEqual(doctor.doctor(self.ctx).verdict, "warn")

    def test_laptop_advice_is_info_with_identical_text(self):
        self._not_ready()
        desktop = self._rows()
        self.outputs[("pmset", "-g", "batt")] = util.Proc(0, "Now drawing from 'AC Power'\n"
                                                           " -InternalBattery-0 100%; charged\n", "")
        laptop = self._rows()
        for key, row in laptop.items():
            self.assertEqual(row.level, "info")
            self.assertEqual((row.title, row.detail, row.remedy),
                             (desktop[key].title, desktop[key].detail, desktop[key].remedy))
        self.assertEqual(doctor.doctor(self.ctx).verdict, "ok")

    def test_laptop_ready_still_passes(self):
        self.outputs[("pmset", "-g", "batt")] = util.Proc(0, " -InternalBattery-0\n", "")
        self.assertTrue(all(c.level == "pass" for c in self._rows().values()))

    def test_unreadable_pmset_emits_one_info_row(self):
        for proc in (util.Proc(0, "unparseable\n", ""), util.Proc(127, "", "missing"),
                     util.Proc(124, " sleep 0\n", "timeout")):
            with self.subTest(proc=proc):
                self.outputs[("pmset", "-g")] = proc
                rows = self._rows()
                power = [c for c in rows.values() if c.id.startswith("power.") and c.id != "power.filevault"]
                self.assertEqual(len(power), 1)
                self.assertEqual((power[0].id, power[0].level, power[0].remedy), ("power.settings", "info", None))
                self.assertIn("could not be read", power[0].title)
                self.assertEqual(rows["power.filevault"].level, "pass")
                self.assertEqual(rows["scheduler.login"].level, "pass")

    def test_each_failed_probe_has_one_info_row(self):
        for argv in self.outputs:
            self.outputs[argv] = util.Proc(1, "", "unavailable")
        rows = self._rows()
        self.assertEqual(set(rows), {"power.battery", "power.settings", "power.filevault", "scheduler.login"})
        self.assertTrue(all(c.level == "info" and c.remedy is None for c in rows.values()))
        self.assertEqual(doctor.doctor(self.ctx).verdict, "ok")

    def test_unparseable_battery_filevault_and_login(self):
        for argv in self.outputs:
            if argv != ("pmset", "-g"):
                self.outputs[argv] = util.Proc(0, "unparseable", "")
        rows = self._rows()
        for key in ("power.battery", "power.filevault", "scheduler.login"):
            self.assertEqual(rows[key].level, "info")
            self.assertIsNone(rows[key].remedy)

    def test_malformed_values_cannot_pass_or_offer_a_fix(self):
        self.outputs[("pmset", "-g")] = util.Proc(0, " sleep unknown\n autorestart ?\n womp -1\n", "")
        for key in ("power.sleep", "power.autorestart", "power.womp"):
            row = self._rows()[key]
            self.assertEqual((row.level, row.detail, row.remedy), ("info", "Setting could not be read", None))

    def test_missing_settings_are_unreadable(self):
        self.outputs[("pmset", "-g")] = util.Proc(0, " womp 1\n", "")
        rows = self._rows()
        self.assertEqual(rows["power.autorestart"].level, "info")
        self.assertIsNone(rows["power.autorestart"].remedy)
        self.assertEqual((rows["power.sleep"].level, rows["power.sleep"].remedy), ("info", None))

    def test_autologin_for_someone_else_warns(self):
        self._login_prefs({"autoLoginUser": "another-user"})
        self.assertEqual(self._rows()["scheduler.login"].level, "warn")

    def test_invalid_login_plist_type_is_unreadable(self):
        for prefs in (["operator"], {"autoLoginUser": 1}):
            self._login_prefs(prefs)
            row = self._rows()["scheduler.login"]
            self.assertEqual((row.level, row.remedy), ("info", None))

    def test_login_check_only_for_launchd(self):
        with mock.patch("airship.host.scheduler.status", return_value={"backend": "cron", "installed": True}):
            self.assertNotIn("scheduler.login", self._rows())
        self.assertTrue(all(call[0] != "defaults" for call in self.calls))

    def test_non_macos_has_no_rows_and_no_probes(self):
        for name in ("linux", "other"):
            with mock.patch.object(platform, "os_name", return_value=name):
                self.assertEqual(platform.power_status(login=True), {})
                self.assertEqual(self._rows(), {})
        self.assertEqual(self.calls, [])

    def test_host_check_contains_the_same_rows(self):
        self._not_ready()
        report = hosts.check(self.ctx, self.cfg.self_id)["hosts"][self.cfg.self_id]
        rows = {c["id"]: c for c in report["checks"]}
        self.assertEqual(rows["power.sleep"]["remedy"], "sudo pmset -a sleep 0")
        self.assertEqual(rows["scheduler.login"]["level"], "warn")

    def test_probe_os_errors_degrade(self):
        with mock.patch.object(util, "_runner", side_effect=OSError("unavailable")):
            rows = self._rows()
        self.assertEqual(len(rows), 4)
        self.assertTrue(all(c.level == "info" for c in rows.values()))
