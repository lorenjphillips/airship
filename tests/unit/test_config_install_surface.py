"""Install lifecycle tests; service, tmux and runtime edges are always fake."""
import copy
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import zipfile
from argparse import Namespace
from unittest import mock

from airship import config, errors, inventory, paths, store, transport, util
from airship.install import _digest, _probe_python, _record
from airship.install import doctor, hosts, init, skill, tour, uninstall
from airship.model import Caller, Check, Envelope, Report, Unit
from airship.runtimes.base import ToolCheck
from tests.unit.test_config_install_config import HomeTest
from tests.fakes.transport import FakeTransport

ROOT = Path(__file__).resolve().parents[2]


class TestInit(HomeTest):
    def setUp(self):
        super().setUp()
        runner = mock.patch.object(util, "_runner", return_value=util.Proc(0, "", ""))
        runner.start()
        self.addCleanup(runner.stop)

    def test_no_scheduler_without_tic_records_only_internal_changes(self):
        self.cfg.raw["hosts"] = {"desk": {}}
        with mock.patch("airship.framework.loader.extract_builtins", return_value=[]), mock.patch("airship.host.scheduler.install", side_effect=AssertionError("no services")), mock.patch("airship.install.terminfo.shutil.which", return_value=None):
            result = init.init(self.ctx, scheduler=False)
        self.assertEqual(result["permissions"]["mode"], "ask")
        self.assertFalse(result["scheduler"]["installed"])
        self.assertEqual(result["files_outside_home"], [])
        self.assertTrue(store.read_json(paths.install_file())["initialized"])
        self.assertTrue(paths.config_file().exists())
        self.assertTrue(paths.host_file().exists())
        self.assertIn("no default models", result["message"])

    def test_dry_run_previews_service_files_without_creating_anything(self):
        self.ctx.dry_run = True
        for kind, count in (("launchd", 3), ("systemd", 5), ("cron", 1)):
            with self.subTest(kind=kind), mock.patch("airship.host.scheduler.backend", return_value=kind), \
                    mock.patch.object(util, "run", side_effect=AssertionError("dry run executed a command")):
                result = init.init(self.ctx)
                self.assertEqual(len(result["files_outside_home"]), count)
                self.assertEqual(result["scheduler"]["backend"], kind)
                if kind != "cron":
                    self.assertTrue(all(Path(p).is_relative_to(Path.home()) for p in result["files_outside_home"]))
                self.assertFalse(paths.home().exists())
        result = init.init(self.ctx, scheduler=False)
        self.assertEqual(result["files_outside_home"], [])
        self.assertFalse(result["scheduler"]["installed"])

    def test_bare_rerun_keeps_an_earlier_no_scheduler_choice(self):
        self.cfg.raw["hosts"] = {"desk": {}}
        calls = []
        def fake_install(argv_by_period):
            calls.append(argv_by_period)
            return []
        with mock.patch("airship.framework.loader.extract_builtins", return_value=[]), \
             mock.patch("airship.host.scheduler.install", side_effect=fake_install), \
             mock.patch("airship.host.scheduler.status", return_value={"backend": "none", "installed": False, "entries": []}), \
             mock.patch("airship.host.server.rehost", return_value={"hosted_by": "cli", "service": None}):
            base = dict(framework="default", permissions="ask", unattended=False, confirm=None, host_mode=False, provided=set())
            init.cmd_init(self.ctx, Namespace(**base, no_scheduler=True, scheduler=False))
            self.assertIs(store.read_json(paths.install_file())["scheduler"], False)
            init.cmd_init(self.ctx, Namespace(**base, no_scheduler=False, scheduler=False))
            self.assertEqual(calls, [], "a bare init must keep the earlier --no-scheduler choice")
            init.cmd_init(self.ctx, Namespace(**base, no_scheduler=False, scheduler=True))
            self.assertEqual(len(calls), 1)
            self.assertIs(store.read_json(paths.install_file())["scheduler"], True)
            init.cmd_init(self.ctx, Namespace(**base, no_scheduler=False, scheduler=False))
            self.assertEqual(len(calls), 2, "once installed, a bare init keeps the scheduler")
            with self.assertRaises(errors.AirshipError):
                init.cmd_init(self.ctx, Namespace(**base, no_scheduler=True, scheduler=True))

    def test_permission_confirmation_happens_before_writes(self):
        with self.assertRaises(errors.AirshipError) as caught:
            init.init(self.ctx, permissions="unattended", scheduler=False)
        self.assertEqual(caught.exception.code, "confirmation_required")
        self.assertFalse(paths.home().exists())

    def test_worker_init_does_not_create_controller_config(self):
        config._apply(inventory.host_doc(self.cfg, "desk"))
        self.ctx.set("cfg", config.load())
        with mock.patch("airship.framework.loader.extract_builtins", return_value=[]):
            init.init(self.ctx, scheduler=False, host_mode=True)
        self.assertFalse(paths.config_file().exists())
        with self.assertRaises(errors.AirshipError) as caught:
            init.init(self.ctx, scheduler=False)
        self.assertEqual(caught.exception.code, "not_controller")

    def test_scheduler_ownership_metadata_is_preserved(self):
        dest = self.root / "service.plist"
        dest.write_text("test")
        def install_fake(argv):
            store.write_json(paths.install_file(), {"outside": [{"kind": "launchd", "path": str(dest), "purpose": "scheduler", "label": "test", "digest": _digest(dest)}]})
            self.assertEqual(sorted(argv), [60, 600])
            return [str(dest)]
        with mock.patch("airship.framework.loader.extract_builtins", return_value=[]), mock.patch("airship.host.scheduler.install", side_effect=install_fake), mock.patch("airship.host.scheduler.status", return_value={"backend": "launchd", "installed": True}), mock.patch("airship.host.scheduler.backend", return_value="launchd"), mock.patch("airship.host.server.rehost", return_value={"hosted_by": "launchd", "service": "test"}):
            result = init.init(self.ctx)
        self.assertIn(str(dest), result["files_outside_home"])
        self.assertEqual(store.read_json(paths.install_file())["outside"][0]["purpose"], "scheduler")

    def test_python_probe_requires_actual_execution_and_version(self):
        self.assertEqual(_probe_python(sys.executable), sys.executable)
        self.assertIsNone(_probe_python("/does/not/exist"))
        fake = self.root / "fake-python"
        fake.write_text('#!/bin/sh\necho "Python 3.99.0"\n')
        fake.chmod(0o755)
        self.assertIsNone(_probe_python(str(fake)))


class TestSkill(HomeTest):
    def test_generated_skill_records_digest_and_keeps_user_edits(self):
        fake = FakeTransport({"desk": Envelope("guide", "desk", data={"text": "---\nname: airship\n---\nGuide\n"})})
        with fake.installed():
            result = skill.install(self.ctx, "claude")
            file = Path(result["files"][0])
            self.assertTrue(file.exists())
            skill.install(self.ctx, "claude")
            record = store.read_json(paths.install_file())["outside"][0]
            self.assertEqual(record["digest"], _digest(file.parent))
            file.write_text("User edits")
            with self.assertRaises(errors.AirshipError):
                skill.install(self.ctx, "claude")
            self.assertEqual(file.read_text(), "User edits")

    def test_codex_custom_home_and_print(self):
        fake = FakeTransport({"desk": Envelope("guide", "desk", data={"text": "skill text"})})
        with fake.installed(), mock.patch.dict(os.environ, {"CODEX_HOME": str(self.root / "custom")}):
            result = skill.install(self.ctx, "codex")
            self.assertTrue(result["files"][0].startswith(str(self.root / "custom")))
            result = skill.install(self.ctx, "print")
            self.assertEqual(result["files"], [])
            self.assertEqual(self.ctx.raw_output, "skill text")

    def test_refuses_preexisting_unowned_skill(self):
        p = self.root / ".claude/skills/airship"
        p.mkdir(parents=True)
        (p / "SKILL.md").write_text("Existing")
        fake = FakeTransport({"desk": Envelope("guide", "desk", data={"text": "Generated"})})
        with fake.installed(), self.assertRaises(errors.AirshipError):
            skill.install(self.ctx, "claude")


class TestHosts(HomeTest):
    def setUp(self):
        super().setUp()
        self.write_config()

    def test_add_no_deploy_and_validation(self):
        result = hosts.add(self.ctx, "box-b", "another", {"slots": 4, "tags": "one,two"}, deploy=False)
        self.assertFalse(result["deployed"])
        self.assertEqual(result["host"]["tags"], ["one", "two"])
        self.assertEqual(config.load().raw["hosts"]["box-b"]["slots"], 4)
        with self.assertRaises(errors.AirshipError):
            hosts.add(self.ctx, "box-b", "another", {}, deploy=False)
        with self.assertRaises(errors.AirshipError):
            hosts.add(self.ctx, "-invalid", "another", {}, deploy=False)

    def test_host_options_push_all_inventory_copies(self):
        fake = FakeTransport()
        with fake.installed():
            result = hosts.set_(self.ctx, "box-a", {"slots": 5, "evacuate_target": "off"})
        self.assertEqual(result["pushed"], ["desk", "box-a"])
        self.assertFalse(config.load().raw["hosts"]["box-a"]["evacuate_target"])
        self.assertEqual(inventory.get(self.ctx.cfg, "box-a").slots, 5)

    def test_permission_changes_delegate_after_confirmation(self):
        with self.assertRaises(errors.AirshipError) as caught:
            hosts.set_(self.ctx, "box-a", {"permissions": "unattended", "confirm": "unattended desk"})
        self.assertEqual(caught.exception.code, "confirmation_required")
        fake = FakeTransport()
        with fake.installed(), mock.patch("airship.core.policy.caller", return_value=Caller(host="desk")), mock.patch("airship.core.permissions.change", return_value={"to": "unattended"}) as change:
            hosts.set_(self.ctx, "box-a", {"permissions": "unattended", "confirm": "unattended box-a"})
        change.assert_called_once_with(self.ctx, "box-a", "unattended", "unattended box-a", None)

    def test_rm_live_units_force_and_remote_uninstall(self):
        fake = FakeTransport({"box-a": Envelope("ls", "box-a", data={"units": [{"name": "u", "activity": "working"}]})})
        with fake.installed(), self.assertRaises(errors.AirshipError) as caught:
            hosts.rm(self.ctx, "box-a")
        self.assertEqual(caught.exception.code, "host_has_units")
        with fake.installed():
            result = hosts.rm(self.ctx, "box-a", force=True, uninstall=True)
        self.assertEqual(result["removed"], "box-a")
        self.assertNotIn("box-a", config.load().raw["hosts"])
        self.assertIn(("call", "box-a", ["uninstall"]), fake.calls)

    def test_deploy_writes_verified_archive_and_absolute_wrapper(self):
        from tests.unit.test_config_install_transport import TestTransport
        # Reuse only the shim construction, so deployment still never invokes real SSH.
        harness = TestTransport(methodName="test_classification")
        harness.setUp()
        self.addCleanup(harness.doCleanups)
        worker = harness.root / "box-a"
        harness.cfg.raw["hosts"].pop("down")
        harness.cfg.raw["hosts"].pop("box-b")
        self.ctx.set("cfg", harness.cfg)
        self.ctx.set("host_id", "desk")
        config.save(harness.cfg)
        with mock.patch.object(hosts, "_archive", return_value=b"verified zipapp bytes"), mock.patch("airship.framework.loader.sync", return_value={"digest": "framework-sum"}), mock.patch.object(transport, "call", return_value=Envelope("init", "box-a", data={})) as remote:
            result = hosts.deploy(self.ctx, "box-a")
        self.assertTrue(result["ok"])
        self.assertTrue(any(call.args[2][:2] == ["init", "--host-mode"] for call in remote.call_args_list))
        self.assertTrue(Path(result["python"]).is_absolute())
        self.assertEqual((worker / ".airship/lib/airship.pyz").read_bytes(), b"verified zipapp bytes")
        self.assertTrue((worker / ".airship/bin/airship").read_text().startswith("#!/bin/sh\nexec /"))
        self.assertEqual(result["framework_digest"], "framework-sum")

    def test_source_deploy_builds_current_code_instead_of_reusing_installed_archive(self):
        paths.ensure_layout()
        with zipfile.ZipFile(paths.zipapp(), "w") as installed:
            installed.writestr("airship/__init__.py", 'VERSION = "0.0.0"\n')
        previous = paths.zipapp().read_bytes()
        archive = hosts._archive()
        with zipfile.ZipFile(io.BytesIO(archive)) as package:
            self.assertEqual(package.read("airship/__init__.py"), (ROOT / "airship/__init__.py").read_bytes())
            self.assertEqual(package.read("airship/install/hosts.py"), (ROOT / "airship/install/hosts.py").read_bytes())
            self.assertEqual(package.read("airship/data/xterm-ghostty.terminfo"), (ROOT / "airship/data/xterm-ghostty.terminfo").read_bytes())
        self.assertEqual(paths.zipapp().read_bytes(), previous)

    def test_local_redeploy_preserves_no_scheduler_choice(self):
        store.write_json(paths.install_file(), {"initialized": True, "scheduler": False})
        with mock.patch.object(hosts, "_archive", return_value=b"verified zipapp bytes"), \
                mock.patch.object(config, "_test_services_disabled", return_value=False), \
                mock.patch.object(util, "_runner", side_effect=AssertionError("native command reached")), \
                mock.patch.object(config, "_push", return_value={"pushed": ["desk"], "stale": []}), \
                mock.patch("airship.framework.loader.sync", return_value={}), \
                mock.patch("airship.framework.loader.extract_builtins", return_value=[]), \
                mock.patch("airship.host.scheduler.install", side_effect=AssertionError("redeploy enabled services")):
            result = hosts.deploy(self.ctx, "desk")
        self.assertTrue(result["ok"])
        self.assertIs(store.read_json(paths.install_file())["scheduler"], False)


class TestDoctor(HomeTest):
    def _doctor(self, **opts):
        with mock.patch("airship.host.platform.python_status", return_value=Check("python", "pass", "Python")), mock.patch("airship.host.tmux.version", return_value=(3, 5)), mock.patch("airship.host.scheduler.status", return_value={"backend": "none", "installed": False}), mock.patch("airship.runtimes.names", return_value=["test-runtime"]), mock.patch("airship.runtimes.get", return_value=mock.Mock(check=lambda: ToolCheck(True, "/runtime", "1", logged_in=True), sign_in_status=lambda: True)):
            return doctor.doctor(self.ctx, **opts)

    def test_init_missing_then_initialized(self):
        result = self._doctor()
        self.assertEqual(result.verdict, "fail")
        self.assertTrue(any(c.id == "init.missing" for c in result.checks))
        store.write_json(paths.install_file(), {"initialized": True})
        self.assertEqual(self._doctor().verdict, "ok")

    def test_details_are_plain_strings_and_passes_carry_no_remedy(self):
        store.write_json(paths.install_file(), {"initialized": True})
        report = self._doctor()
        for check in report.checks:
            with self.subTest(check=check.id):
                self.assertIsInstance(check.detail, str)
                self.assertNotEqual(check.detail, "None")
                self.assertFalse(check.detail.startswith("("), check.detail)
                if check.level == "pass":
                    self.assertIsNone(check.remedy)
        by_id = {c.id: c for c in report.checks}
        self.assertEqual(by_id["tmux.version"].detail, "3.5")
        self.assertEqual(by_id["runtime.test-runtime.login"].detail, "logged in (shell context; no managed tmux server is running)")
        self.assertEqual(by_id["scheduler"].detail, "backend: none")
        self.assertTrue(by_id["permissions"].title.startswith("Permission mode: "))
        self.assertIn("--python", by_id["python.wrapper"].remedy or "--python") if "python.wrapper" in by_id else None
        report = self._doctor(canary=True) if False else None  # the canary is covered below

    def test_canary_rows_per_step_and_failing_verdict_exits_refused(self):
        store.write_json(paths.install_file(), {"initialized": True})
        steps = [{"name": "start orchestrator", "ok": True, "ms": 12, "detail": "desk:t-orch"},
                 {"name": "verify delivery", "ok": False, "ms": 3, "detail": "no receipt"}]
        with mock.patch("airship.install.tour.tour", return_value={"steps": steps, "kept": []}):
            report = self._doctor(canary=True)
        rows = {c.id: c for c in report.checks if c.id.startswith("canary.")}
        self.assertEqual(set(rows), {"canary.stub.start-orchestrator", "canary.stub.verify-delivery"})
        self.assertEqual((rows["canary.stub.verify-delivery"].level, rows["canary.stub.verify-delivery"].detail), ("fail", "no receipt"))
        self.assertEqual(report.verdict, "fail")
        args = Namespace(host=None, mesh=False, canary=False, repair=False, live=False, strict=False)
        with mock.patch.object(doctor, "doctor", return_value=report), self.assertRaises(errors.AirshipError) as caught:
            doctor.cmd_doctor(self.ctx, args)
        self.assertEqual((caught.exception.exit_code, caught.exception.code), (6, "requirement_missing"))
        self.assertEqual(caught.exception.data["verdict"], "fail")
        self.assertIn("canary.stub.verify-delivery", caught.exception.details["failed"])
        okay = Report(checks=[Check("x", "pass", "fine")])
        with mock.patch.object(doctor, "doctor", return_value=okay):
            self.assertEqual(doctor.cmd_doctor(self.ctx, args)["verdict"], "ok")
        warned = Report(checks=[Check("x", "warn", "hm")])
        with mock.patch.object(doctor, "doctor", return_value=warned):
            self.assertEqual(doctor.cmd_doctor(self.ctx, args)["verdict"], "warn")

    def test_broken_config_still_produces_report(self):
        from airship.context import Ctx
        ctx = Ctx(loaders={"cfg": lambda c: (_ for _ in ()).throw(errors.usage("broken", "config_invalid"))})
        self.ctx = ctx
        self.assertTrue(any(c.id == "config.invalid" for c in self._doctor().checks))

    def test_python_developer_stub_is_not_executed(self):
        self.cfg.raw["hosts"]["desk"]["python"] = "/usr/bin/python3"
        with mock.patch.object(doctor.sys, "platform", "darwin"), mock.patch.object(doctor, "_developer_tools", return_value=False), mock.patch.object(doctor, "_probe_python", side_effect=AssertionError("must not run stub")):
            report = self._doctor()
        self.assertTrue(any(c.id == "python.stub" and c.level == "fail" for c in report.checks))

    def test_mesh_checks_both_directions_and_version_skew(self):
        self.cfg.raw["hosts"]["desk"]["ssh"] = "desk-route"
        fake = FakeTransport({"box-a": lambda h, argv: Envelope("version", h, data={"version": "999.0.0"}) if argv == ["version"] else Envelope("host check", h, data={"hosts": {"desk": {"verdict": "ok"}}})})
        with fake.installed():
            report = self._doctor(mesh=True)
        self.assertIn(("call", "box-a", ["host", "check", "desk"]), fake.calls)
        self.assertTrue(any(c.id == "mesh.box-a.version" and c.level == "fail" for c in report.checks))


class TestUninstall(HomeTest):
    def setUp(self):
        super().setUp()
        self.cfg.raw["hosts"] = {"desk": {}}
        paths.ensure_layout()
        self.server = mock.Mock(socket_path="/tmp/airship-test-uninstall")
        self.server.panes.return_value = []
        self.patches = [mock.patch("airship.host.tmux.managed", return_value=self.server),
                        mock.patch("airship.host.tmux.watched", return_value=[]),
                        mock.patch("airship.core.units.list_units", return_value=[]),
                        mock.patch.object(uninstall, "_run", return_value=None)]
        for p in self.patches:
            p.start()
            self.addCleanup(p.stop)

    def test_recorded_files_remove_unchanged_and_keep_edits(self):
        original = self.root / "skill"
        original.mkdir()
        (original / "SKILL.md").write_text("generated")
        changed = self.root / "edited-skill"
        changed.mkdir()
        (changed / "SKILL.md").write_text("generated")
        _record("skill", original)
        _record("skill", changed)
        (changed / "SKILL.md").write_text("changed")
        link = self.root / "link"
        link.symlink_to(paths.bin_wrapper())
        _record("symlink", link, target=str(paths.bin_wrapper()))
        result = uninstall.uninstall(self.ctx)
        self.assertFalse(original.exists())
        self.assertFalse(link.is_symlink())
        self.assertTrue(changed.exists())
        self.assertEqual(result["kept"][0]["reason"], "edited")
        self.assertFalse(paths.home().exists())

    def test_dry_run_changes_nothing_and_keep_data(self):
        config.save(self.cfg)
        self.ctx.dry_run = True
        before = paths.config_file().read_bytes()
        result = uninstall.uninstall(self.ctx, keep_data=True)
        self.assertEqual(paths.config_file().read_bytes(), before)
        self.assertTrue(paths.run_dir().exists())
        self.ctx.dry_run = False
        uninstall.uninstall(self.ctx, keep_data=True)
        self.assertTrue(paths.config_file().exists())
        self.assertFalse(paths.run_dir().exists())

    def test_runtime_owned_files_are_reported_kept_and_untouched(self):
        home = Path(os.environ["HOME"])
        (home / ".claude.json").write_text("{}")
        (home / ".codex" / "tmp").mkdir(parents=True)
        with mock.patch("airship.host.tmux.managed") as managed, mock.patch("airship.host.tmux.watched", return_value=[]), mock.patch("airship.core.units.list_units", return_value=[]):
            managed.return_value.panes.return_value = []
            managed.return_value.socket_path = "/tmp/none"
            result = uninstall.uninstall(self.ctx, keep_data=True)
        kept = {row["path"]: row["reason"] for row in result["kept"]}
        self.assertEqual(kept.get(str(home / ".claude.json")), "owned by claude")
        self.assertEqual(kept.get(str(home / ".codex")), "owned by codex")
        self.assertTrue((home / ".claude.json").exists())
        self.assertTrue((home / ".codex" / "tmp").exists())

    def test_live_unit_and_active_move_guards(self):
        unit = Unit("example", "desk")
        self.server.panes.return_value = [mock.Mock(unit="example", pane_dead=False)]
        with mock.patch("airship.core.units.list_units", return_value=[unit]), self.assertRaises(errors.AirshipError) as caught:
            uninstall.uninstall(self.ctx)
        self.assertEqual(caught.exception.code, "units_running")
        store.write_json(paths.moves_dir() / "operation.src.json", {"id": "operation", "state": "frozen"})
        with self.assertRaises(errors.AirshipError) as caught:
            uninstall.uninstall(self.ctx, stop_units=True)
        self.assertEqual(caught.exception.code, "move_in_progress")

    def test_unit_caller_refused(self):
        self.ctx.set("caller", Caller(kind="unit", unit="example"))
        with self.assertRaises(errors.AirshipError) as caught:
            uninstall.uninstall(self.ctx)
        self.assertEqual(caught.exception.code, "operator_only")

    def test_trust_only_reverses_owned_key(self):
        trust = self.root / ".claude.json"
        store.write_json(trust, {"projects": {"owned": {"hasTrustDialogAccepted": True}, "other": {"hasTrustDialogAccepted": True}}, "unchanged": 1})
        store.write_json(paths.install_file(), {"outside": [{"kind": "claude_trust", "path": str(trust), "key": "owned", "previous": None}]})
        uninstall.uninstall(self.ctx)
        data = store.read_json(trust)
        self.assertFalse(data["projects"]["owned"]["hasTrustDialogAccepted"])
        self.assertTrue(data["projects"]["other"]["hasTrustDialogAccepted"])
        self.assertEqual(data["unchanged"], 1)

    def test_all_hosts_failure_preserves_controller(self):
        self.cfg.raw["hosts"]["box-a"] = {"ssh": "worker"}
        config.save(self.cfg)
        fake = FakeTransport()
        fake.down.add("box-a")
        with fake.installed(), self.assertRaises(errors.AirshipError) as caught:
            uninstall.cmd_uninstall(self.ctx, Namespace(host="all", keep_data=False, stop_units=False))
        self.assertEqual(caught.exception.exit_code, 8)
        self.assertTrue(paths.config_file().exists())

    def test_dirty_unregistered_worktree_is_moved_out_before_home_deletion(self):
        worktree = paths.worktrees_dir() / "repo" / "unit"
        worktree.mkdir(parents=True)
        (worktree / "user.txt").write_text("precious data")
        result = uninstall.uninstall(self.ctx)
        kept = next(row for row in result["kept"] if row["path"] == str(worktree))
        self.assertEqual((Path(kept["moved_to"]) / "user.txt").read_text(), "precious data")


class TestTour(HomeTest):
    def test_tour_uses_separate_names_and_cleans_up_even_when_ask_fails(self):
        from airship.model import Capacity
        names = []
        def start(ctx, spec, **kw):
            names.append(spec.name)
            return Unit(spec.name, "desk")
        with mock.patch("airship.core.placement.capacity", return_value=Capacity(slots=2, used=0)), mock.patch("airship.core.units.start", side_effect=start), mock.patch("airship.core.units.wait_until", return_value={"met": True}), mock.patch("airship.core.units.stop") as stop, mock.patch("airship.core.units.close") as close, mock.patch("airship.core.decisions.ask", side_effect=errors.usage("simulated failure")):
            result = tour.tour(self.ctx)
        self.assertTrue(all(n.startswith("tour-") for n in names))
        self.assertEqual(stop.call_count, 2)
        self.assertEqual(close.call_count, 2)
        self.assertFalse(result["steps"][-1]["ok"])

    def test_tour_needs_two_free_slots_and_never_keeps_a_half_started_tour(self):
        from airship.model import Capacity
        with mock.patch("airship.core.placement.capacity", return_value=Capacity(slots=2, used=1)), mock.patch("airship.core.units.start") as start:
            with self.assertRaises(errors.AirshipError) as caught:
                tour.tour(self.ctx)
            start.assert_not_called()
        self.assertEqual((caught.exception.code, caught.exception.exit_code), ("no_capacity", 3))
        self.assertIn("two free slots", caught.exception.message)
        self.assertIn("--slots", caught.exception.hint)
        started = []
        def start_once(ctx, spec, **kw):
            if started:
                raise errors.no_capacity("no free slots")
            started.append(spec.name)
            return Unit(spec.name, "desk")
        with mock.patch("airship.core.placement.capacity", return_value=Capacity(slots=3, used=0)), mock.patch("airship.core.units.start", side_effect=start_once), mock.patch("airship.core.units.stop") as stop, mock.patch("airship.core.units.close") as close:
            result = tour.tour(self.ctx, keep=True)
        self.assertEqual(result["kept"], [])
        self.assertEqual((stop.call_count, close.call_count), (1, 1))
        self.assertFalse(result["steps"][-1]["ok"])


class TestGitPreservation(HomeTest):
    def test_kept_worktree_preserves_mirror_metadata_and_remains_usable(self):
        self.cfg.raw["hosts"] = {"desk": {}}
        paths.ensure_layout()
        repo = self.root / "source"
        repo.mkdir()
        def git(cwd, *args):
            cp = subprocess.run(["git", "-C", str(cwd), *args], stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=15,
                                env={**os.environ, "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1"})
            self.assertEqual(cp.returncode, 0, cp.stderr)
            return cp.stdout
        git(repo, "init", "--quiet")
        git(repo, "config", "user.name", "Test Operator")
        git(repo, "config", "user.email", "operator@example.invalid")
        (repo / "data.txt").write_text("original\n")
        git(repo, "add", "data.txt")
        git(repo, "commit", "--quiet", "-m", "fixture")
        mirror = paths.mirrors_dir() / "example.git"
        git(repo, "clone", "--bare", str(repo), str(mirror))
        worktree = paths.worktrees_dir() / "example" / "unit"
        git(mirror, "worktree", "add", "--detach", str(worktree), "HEAD")
        (worktree / "data.txt").write_text("user changes\n")
        store.write_json(paths.repos_index(), {"worktrees": {str(worktree): {"repo": str(mirror), "unit": "unit"}}})
        server = mock.Mock(socket_path="/tmp/airship-test-git-preservation")
        server.panes.return_value = []
        with mock.patch("airship.host.tmux.managed", return_value=server), mock.patch("airship.host.tmux.watched", return_value=[]), mock.patch("airship.core.units.list_units", return_value=[]), mock.patch.object(uninstall, "_run", wraps=uninstall._run):
            # Intercept only tmux. Real git operations remain inside this temporary fixture.
            real_run = uninstall._run
            with mock.patch.object(uninstall, "_run", side_effect=lambda argv: None if argv[0] == "tmux" else real_run(argv)):
                result = uninstall.uninstall(self.ctx)
        kept = Path(next(row["moved_to"] for row in result["kept"] if row["path"] == str(worktree)))
        self.assertEqual((kept / "data.txt").read_text(), "user changes\n")
        self.assertIn("data.txt", git(kept, "status", "--porcelain"))
        gitdir = Path(git(kept, "rev-parse", "--absolute-git-dir").strip())
        self.assertTrue(gitdir.exists())
        self.assertFalse(paths.home().exists())


class TestDoctorFanout(HomeTest):
    def test_all_hosts_returns_partial_report_on_unreachable_worker(self):
        fake = FakeTransport({"desk": Envelope("doctor", "desk", data={"checks": [{"id": "python", "level": "pass", "title": "Python"}]})})
        fake.down.add("box-a")
        args = Namespace(host="all", mesh=False, canary=False, repair=False, live=False, strict=False)
        with fake.installed(), self.assertRaises(errors.AirshipError) as caught:
            doctor.cmd_doctor(self.ctx, args)
        self.assertEqual(caught.exception.exit_code, 8)
        self.assertEqual(caught.exception.data["verdict"], "fail")
        self.assertEqual(caught.exception.data["checks"][0]["id"], "desk.python")


class TestPartialUninstallInventory(HomeTest):
    def test_retry_forgets_completed_worker_when_later_worker_refuses(self):
        self.cfg.raw["hosts"]["box-b"] = {"ssh": "another"}
        config.save(self.cfg)
        fake = FakeTransport({
            "box-a": Envelope("uninstall", "box-a", data={"hosts": {"box-a": {"removed": [], "kept": []}}}),
            "box-b": Envelope("uninstall", "box-b", ok=False,
                              error=errors.refused("live units", "units_running").to_json()),
        })
        with fake.installed(), self.assertRaises(errors.AirshipError) as caught:
            uninstall.cmd_uninstall(self.ctx, Namespace(host="all", keep_data=False, stop_units=False))
        self.assertEqual(caught.exception.code, "units_running")
        self.assertEqual(set(config.load().raw["hosts"]), {"desk", "box-b"})
        self.assertEqual(set(self.ctx.cfg.raw["hosts"]), {"desk", "box-b"})
        fake.down.add("box-a")  # The removed CLI cannot answer a second uninstall.
        fake.responses["box-b"] = Envelope("uninstall", "box-b", data={"hosts": {"box-b": {"removed": [], "kept": []}}})
        with fake.installed(), mock.patch.object(uninstall, "uninstall", return_value={}):
            retried = uninstall.cmd_uninstall(self.ctx, Namespace(host="all", keep_data=False, stop_units=False))
        self.assertEqual(set(retried["hosts"]), {"desk", "box-b"})

    def test_interruption_retains_only_workers_that_still_need_uninstall(self):
        self.cfg.raw["hosts"]["box-b"] = {"ssh": "another"}
        config.save(self.cfg)
        succeeded = Envelope("uninstall", "box-a", data={"hosts": {"box-a": {"removed": [], "kept": []}}})
        with mock.patch.object(transport, "call", side_effect=[succeeded, KeyboardInterrupt]), \
                self.assertRaises(KeyboardInterrupt):
            uninstall.cmd_uninstall(self.ctx, Namespace(host="all", keep_data=False, stop_units=False))
        self.assertEqual(set(config.load().raw["hosts"]), {"desk", "box-b"})

    def test_failed_dry_run_retains_original_inventory(self):
        self.ctx.dry_run = True
        self.cfg.raw["hosts"]["box-b"] = {"ssh": "another"}
        config.save(self.cfg)
        before = paths.config_file().read_bytes()
        fake = FakeTransport({"box-b": Envelope("uninstall", "box-b", ok=False,
                                               error=errors.refused("live units", "units_running").to_json())})
        with fake.installed(), self.assertRaises(errors.AirshipError):
            uninstall.cmd_uninstall(self.ctx, Namespace(host="all", keep_data=False, stop_units=False))
        self.assertEqual(paths.config_file().read_bytes(), before)

    def test_retry_forgets_completed_workers_when_controller_refuses(self):
        config.save(self.cfg)
        fake = FakeTransport({"box-a": Envelope("uninstall", "box-a", data={"hosts": {"box-a": {"removed": [], "kept": []}}})})
        with fake.installed(), mock.patch.object(uninstall, "uninstall", side_effect=errors.refused("live units", "units_running")), \
                self.assertRaises(errors.AirshipError) as caught:
            uninstall.cmd_uninstall(self.ctx, Namespace(host="all", keep_data=False, stop_units=False))
        self.assertEqual(caught.exception.code, "units_running")
        self.assertEqual(set(config.load().raw["hosts"]), {"desk"})

    def test_retry_keeps_only_workers_that_still_need_uninstall(self):
        self.cfg.raw["hosts"]["box-b"] = {"ssh": "another"}
        config.save(self.cfg)
        fake = FakeTransport({"box-a": Envelope("uninstall", "box-a", data={"hosts": {"box-a": {"removed": [], "kept": [], "stopped_units": []}}})})
        fake.down.add("box-b")
        with fake.installed(), self.assertRaises(errors.AirshipError) as caught:
            uninstall.cmd_uninstall(self.ctx, Namespace(host="all", keep_data=False, stop_units=False))
        self.assertEqual(caught.exception.exit_code, 8)
        self.assertEqual(set(config.load().raw["hosts"]), {"desk", "box-b"})
