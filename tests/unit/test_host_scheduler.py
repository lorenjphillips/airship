import os
import plistlib
import shlex
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from airship import errors, paths, store, util
from airship.host import platform, scheduler


class SchedulerTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="airship-scheduler-")
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.patch = mock.patch.dict(os.environ, {"HOME": str(self.root / "user"), "AIRSHIP_HOME": str(self.root / "home")})
        self.patch.start()
        self.addCleanup(self.patch.stop)
        self.calls = []
        self.cron = "MAILTO=you\n3 * * * * unrelated-command\n*/5 * * * * other-install # airship:other\n"
        self.backend = "launchd"
        self.runner = mock.patch.object(util, "_runner", self.run_command)
        self.runner.start()
        self.addCleanup(self.runner.stop)

    def run_command(self, argv, **kwargs):
        self.calls.append((argv, kwargs))
        if argv[0] == "tmux":
            return util.Proc(1, "", "no server running")
        if argv[:2] == ["crontab", "-l"]:
            return util.Proc(0, self.cron, "")
        if argv[:2] == ["crontab", "-"]:
            self.cron = kwargs["input"]
        return util.Proc(0, "", "")

    def install(self, kind, commands=None):
        with mock.patch.object(scheduler, "backend", return_value=kind):
            return scheduler.install(commands or {60: ["/bin/airship", "tick", "--fast"], 600: ["/bin/airship", "tick"]})

    def test_launchd_roundtrip_and_preserve_unrelated_manifest(self):
        store.write_json(paths.install_file(), {"outside": [{"kind": "skill", "path": "/tmp/skill"}]})
        written = self.install("launchd")
        self.assertEqual(len(written), 2)
        records = store.read_json(paths.install_file())["outside"]
        self.assertEqual(len(records), 3)
        periods = []
        for path in written:
            data = plistlib.loads(Path(path).read_bytes())
            periods.append(data["StartInterval"])
            self.assertEqual(data["EnvironmentVariables"]["AIRSHIP_HOME"], str(paths.home()))
            self.assertEqual(data["ProgramArguments"][0], "/bin/airship")
            self.assertFalse(data.get("RunAtLoad", False))
            self.assertFalse(store.lock_path(path).exists())
        self.assertEqual(sorted(periods), [60, 600])
        self.assertEqual(len([a for a, _ in self.calls if "bootstrap" in a]), 2)
        with mock.patch.object(scheduler, "backend", return_value="launchd"):
            self.assertTrue(scheduler.status()["installed"])
            self.assertEqual(len(scheduler.status()["entries"]), 2)
        self.assertEqual(sorted(scheduler.uninstall()), sorted(written))
        self.assertFalse(any(Path(p).exists() for p in written))
        self.assertEqual(store.read_json(paths.install_file())["outside"], [{"kind": "skill", "path": "/tmp/skill"}])
        self.assertEqual(scheduler.uninstall(), [])

    def test_labels_use_the_bundle_prefix_and_legacy_labels_are_retired(self):
        legacy = platform.LEGACY_BUNDLE_PREFIXES[0]
        agents = self.root / "user/Library/LaunchAgents"
        agents.mkdir(parents=True)
        # A recorded legacy scheduler entry, an unrecorded legacy tmux service, and an unrelated plist.
        recorded = agents / f"{legacy}.tick.plist"
        recorded.write_bytes(plistlib.dumps({"Label": f"{legacy}.tick", "ProgramArguments": ["/bin/airship", "tick"]}))
        store.write_json(paths.install_file(), {"outside": [{"kind": "launchd", "purpose": "scheduler", "label": f"{legacy}.tick",
                                                              "path": str(recorded), "digest": util.sha256_bytes(recorded.read_bytes())}]})
        stray = agents / f"{legacy}.tmux.plist"
        stray.write_bytes(plistlib.dumps({"Label": f"{legacy}.tmux", "ProgramArguments": ["/usr/bin/tmux", "-L", "airship", "-D"]}))
        other = agents / "example.other.plist"
        other.write_bytes(plistlib.dumps({"Label": "example.other", "ProgramArguments": ["/bin/true"]}))
        written = self.install("launchd")
        self.assertEqual(sorted(Path(p).name for p in written),
                         [f"{platform.BUNDLE_PREFIX}.tick-fast.plist", f"{platform.BUNDLE_PREFIX}.tick.plist"])
        for path in written:
            self.assertTrue(plistlib.loads(Path(path).read_bytes())["Label"].startswith(platform.BUNDLE_PREFIX + "."))
        self.assertFalse(recorded.exists())
        self.assertFalse(stray.exists())
        self.assertTrue(other.exists())
        booted = [a[2] for a, _ in self.calls if a[:2] == ["launchctl", "bootout"]]
        self.assertEqual(sorted(booted), sorted(f"gui/{os.getuid()}/{legacy}.{stem}" for stem in ("tick", "tmux")))
        self.assertFalse(any(r.get("label", "").startswith(legacy) for r in scheduler._records()))
        self.assertEqual(scheduler.migrate_labels(), [])

    def test_edited_definition_is_kept(self):
        written = self.install("launchd")
        Path(written[0]).write_text("operator edit")
        removed = scheduler.uninstall()
        self.assertNotIn(written[0], removed)
        self.assertTrue(Path(written[0]).is_file())
        self.assertEqual(len(scheduler._records()), 1)

    def test_edited_legacy_definition_blocks_reinstall(self):
        label = platform.LEGACY_BUNDLE_PREFIXES[0] + ".tick"
        path = self.root / "user/Library/LaunchAgents" / (label + ".plist")
        path.parent.mkdir(parents=True)
        path.write_bytes(plistlib.dumps({"Label": label, "ProgramArguments": ["/bin/airship", "tick"]}))
        entry = {"kind": "launchd", "purpose": "scheduler", "label": label,
                 "path": str(path), "digest": util.sha256_file(path)}
        store.write_json(paths.install_file(), {"outside": [entry]})
        edited = plistlib.dumps({"Label": label, "ProgramArguments": ["/bin/airship", "tick", "--fast"]})
        path.write_bytes(edited)
        with self.assertRaises(errors.AirshipError) as caught:
            self.install("launchd")
        self.assertEqual(caught.exception.code, "requirement_missing")
        self.assertEqual(path.read_bytes(), edited)
        self.assertEqual(scheduler._records(), [entry])
        self.assertFalse(any("bootstrap" in a for a, _ in self.calls))

    def test_reinstall_changes_period_and_removes_obsolete(self):
        old = self.install("launchd")
        new = self.install("launchd", {120: ["/bin/airship", "tick", "--fast"]})
        self.assertEqual(len(scheduler._records()), 1)
        self.assertEqual(plistlib.loads(Path(new[0]).read_bytes())["StartInterval"], 120)
        self.assertFalse(Path(next(p for p in old if p not in new)).exists())

    def test_live_server_defers_service_changes_until_explicit_retry(self):
        old = self.install("launchd")
        before = {p: Path(p).read_bytes() for p in old}
        self.calls.clear()
        with mock.patch("airship.host.tmux.Server.running", return_value=True):
            self.assertEqual(self.install("launchd", {120: ["/bin/airship", "tick", "--fast"]}), old)
        self.assertTrue(store.read_json(paths.install_file())["scheduler_pending"])
        self.assertEqual({p: Path(p).read_bytes() for p in old}, before)
        self.assertFalse(any(a[0] == "launchctl" for a, _ in self.calls))
        self.install("launchd", {120: ["/bin/airship", "tick", "--fast"]})
        self.assertFalse(store.read_json(paths.install_file())["scheduler_pending"])

    def test_unchanged_live_reinstall_does_not_unload_jobs_or_mark_pending(self):
        old = self.install("launchd")
        self.calls.clear()
        with mock.patch("airship.host.tmux.Server.running", return_value=True):
            self.assertEqual(self.install("launchd"), old)
        self.assertFalse(store.read_json(paths.install_file())["scheduler_pending"])
        self.assertFalse(any(a[0] == "launchctl" for a, _ in self.calls))

    def test_live_server_defers_systemd_and_cron_changes(self):
        for kind in ("systemd", "cron"):
            with self.subTest(kind=kind):
                old = self.install(kind)
                self.calls.clear()
                cron = self.cron
                with mock.patch("airship.host.tmux.Server.running", return_value=True):
                    self.assertEqual(self.install(kind, {120: ["/bin/airship", "tick", "--fast"]}), old)
                self.assertTrue(store.read_json(paths.install_file())["scheduler_pending"])
                self.assertEqual(self.cron, cron)
                self.assertFalse(any(a[0] in ("systemctl", "crontab") for a, _ in self.calls))

    def test_systemd_units_quote_argv_and_cleanup(self):
        argv = ["/opt/tools/airship", "tick", "space word", 'quote"', "%name", "$HOME", "line\nbreak"]
        written = self.install("systemd", {600: argv})
        self.assertEqual(len(written), 2)
        service = Path(next(p for p in written if p.endswith(".service"))).read_text()
        self.assertIn('"space word"', service)
        self.assertIn('"%%name"', service)
        self.assertIn('"$$HOME"', service)
        self.assertIn('"line\\nbreak"', service)
        timer = Path(next(p for p in written if p.endswith(".timer"))).read_text()
        self.assertIn("OnUnitActiveSec=600s", timer)
        with mock.patch.object(scheduler, "backend", return_value="systemd"):
            self.assertEqual(len(scheduler.status()["entries"]), 1)
        self.assertEqual(set(scheduler.uninstall()), set(written))
        self.assertTrue(any(a == ["systemctl", "--user", "daemon-reload"] for a, _ in self.calls))
        self.assertTrue(any("disable" in a for a, _ in self.calls))

    def test_cron_preserves_other_jobs_and_exact_host_tag(self):
        original = self.cron
        self.install("cron", {60: ["/bin/airship", "tick", "--fast"], 600: ["/bin/airship", "tick", "100%"]})
        self.assertIn(original, self.cron)
        self.assertEqual(self.cron.count("# airship:local"), 2)
        self.assertIn("100\\%", self.cron)
        with mock.patch.object(scheduler, "backend", return_value="cron"):
            self.assertEqual(len(scheduler.status()["entries"]), 2)
        self.install("cron")
        self.assertEqual(self.cron.count("# airship:local"), 2)
        self.assertEqual(scheduler.uninstall(), ["crontab"])
        self.assertEqual(self.cron, original)

    def test_backend_probe_and_invalid_period_has_no_side_effect(self):
        with mock.patch.object(scheduler.platform, "os_name", return_value="macos"):
            self.assertEqual(scheduler.backend(), "launchd")
        with mock.patch.object(scheduler.platform, "os_name", return_value="linux"), mock.patch.object(scheduler.shutil, "which", return_value="/bin/systemctl"):
            self.assertEqual(scheduler.backend(), "systemd")
            with mock.patch.object(util, "_runner", return_value=util.Proc(1, "", "no bus")):
                self.assertEqual(scheduler.backend(), "cron")
        self.calls.clear()
        with mock.patch.object(scheduler, "backend", return_value="cron"):
            for p in (0, -1, True, 1.5):
                with self.assertRaises(errors.AirshipError):
                    scheduler.install({p: ["/bin/airship", "tick"]})
        self.assertEqual(self.calls, [])
        self.assertFalse(paths.install_file().exists())

    def test_cron_read_failure_does_not_overwrite_jobs(self):
        with mock.patch.object(util, "_runner", return_value=util.Proc(1, "", "permission denied")), mock.patch.object(scheduler, "backend", return_value="cron"):
            with self.assertRaises(errors.AirshipError):
                scheduler.install({60: ["/bin/airship", "tick"]})
        self.assertEqual(self.cron.count("airship:local"), 0)

    def test_cron_finite_batches_for_subminute_and_nondivisor_intervals(self):
        self.install("cron", {30: ["/bin/airship", "tick", "--fast"], 420: ["/bin/airship", "tick"]})
        self.assertEqual(self.cron.count("# airship:local"), 2)
        self.assertIn("sleep", self.cron)
        self.assertIn("date +\\%s", self.cron)
        self.assertIn("offset + 30", self.cron)
        self.assertIn("offset + 420", self.cron)

    def test_cron_batch_shell_preserves_argv_and_runs_only_due_slots(self):
        for period, stamp, count in ((30, 120, 2), (420, 420, 1), (420, 480, 0)):
            _, command = scheduler._cron_command(period, [sys.executable, "-c", "import sys; print(repr(sys.argv[1:]))", "two words", "; false", "100%"])
            script = shlex.split(command.replace("\\%", "%"))[-1]
            script = f"date() {{ echo {stamp}; }}; sleep() {{ :; }}; " + script
            p = util._system_run(["/bin/sh", "-c", script])
            self.assertTrue(p.ok, p.err)
            self.assertEqual(p.out.splitlines(), [repr(["two words", "; false", "100%"])] * count)
