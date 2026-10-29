"""Regressions at the boundaries between services (units, inbox, moves, config)."""
import argparse
import dataclasses
import io
import json
import os
from pathlib import Path
import unittest
from unittest import mock

from airship import config, errors, inventory, paths, store, transport, util
from airship.cli import main
from airship.core import activity, delivery, hooks, oneshot, permissions, state, status, units
from airship.model import Activity, Caller, Envelope, LaunchSpec, Observation, UnitSpec
from airship.moves import deps, driver, facts, hostops
from airship.runtimes.claude.adapter import Claude
from airship.runtimes.codex.adapter import Codex
from tests.unit.test_units import UnitFixture
from tests.unit.test_inbox import InboxCase
from tests.unit.test_config_install_config import HomeTest
from tests.unit.test_runtimes_base import _RuntimeTest


class TestUnitBoundaries(UnitFixture):
    def test_role_access_launch_and_report_matrix(self):
        self.host.slots = 100
        with mock.patch.dict(os.environ, HOME=self.tmp, CLAUDE_CONFIG_DIR=self.tmp + "/claude", CODEX_HOME=self.tmp + "/codex"), mock.patch.object(util, "run", return_value=util.Proc(1, "", "")):
            for adapter in (Claude(), Codex()):
                for host_mode in ("ask", "auto", "unattended"):
                    for read in (False, True):
                        with self.subTest(runtime=adapter.name, host_mode=host_mode, read=read):
                            self.host.permissions = {"mode": host_mode}
                            allow = {"access": "read", "bash": ["git"], "write_dirs": [self.cwd]} if read else {}
                            name = f"{adapter.name}-{host_mode}-{read}"
                            plans = []
                            def launch(spec):
                                plan = adapter.launch(spec)
                                plans.append(plan)
                                return plan
                            with mock.patch.object(adapter, "probe", return_value={"permission_modes": True, "permission_prompts": True, "approve_for_me": True}), mock.patch.object(Claude, "_trust_folder"), mock.patch.object(self.rt, "launch", side_effect=launch):
                                u = self.launch(name=name, allow=allow)
                            narrowed = read and host_mode != "unattended"
                            mode = "ask" if narrowed else host_mode
                            plan = plans[-1]
                            self.assertEqual(u.permission, mode)
                            self.assertEqual(plan.env["AIRSHIP_ACCESS"], "read" if narrowed else "write")
                            script = (paths.unit_dir(name) / "launch.sh").read_text()
                            self.assertIn("AIRSHIP_MODE=" + mode, script)
                            if adapter.name == "claude":
                                self.assertEqual("--dangerously-skip-permissions" in plan.argv, mode == "unattended")
                                self.assertEqual("--disallowedTools" in plan.argv, narrowed)
                                if mode != "unattended":
                                    self.assertEqual(plan.argv[plan.argv.index("--permission-mode") + 1], "auto" if mode == "auto" else "acceptEdits")
                                settings = store.read_json(paths.unit_dir(name) / "settings.json")
                                self.assertEqual(bool(settings.get("skipDangerousModePermissionPrompt")), mode == "unattended")
                            else:
                                self.assertEqual("--dangerously-bypass-approvals-and-sandbox" in plan.argv, mode == "unattended")
                                self.assertEqual('sandbox_mode="read-only"' in plan.argv, narrowed)
                                self.assertEqual("--approve-for-me" in plan.argv, mode == "auto")
                                if mode == "ask" and not narrowed:
                                    self.assertEqual(plan.argv[plan.argv.index("-s") + 1], "workspace-write")
                            shown = units.show(self.ctx, name)["unit"]["permissions"]
                            reported = next(row for row in status.host_status(self.ctx)["units"] if row["name"] == name)["permissions"]
                            for actual in (shown, reported):
                                self.assertEqual(actual["mode"], mode)
                                self.assertEqual(actual["read_only"], narrowed)
                                self.assertEqual(actual["matches_host"], mode == host_mode)
                            # Reporting must retain launch permissions when host policy changes.
                            self.host.permissions = {"mode": "ask" if host_mode == "unattended" else "unattended"}
                            self.assertEqual(units.show(self.ctx, name)["unit"]["permissions"]["read_only"], narrowed)

    def test_restart_recomputes_role_narrowing_on_unattended_host(self):
        u = self.launch(allow={"access": "read"})
        self.assertTrue(units.show(self.ctx, u.name)["unit"]["permissions"]["read_only"])
        self.host.permissions = {"mode": "unattended"}
        units.restart(self.ctx, u.name)
        self.assertEqual(units.find(u.name).permission, "unattended")
        self.assertEqual(self.rt.launched[-1].env["AIRSHIP_ACCESS"], "write")
        self.assertFalse(units.show(self.ctx, u.name)["unit"]["permissions"]["read_only"])
        self.assertEqual(store.read_json(paths.unit_dir(u.name) / "spec.json")["allow"], {"access": "read"})

    def test_legacy_read_only_launch_reports_adapter_permissions(self):
        u = self.launch(allow={"access": "read"})
        def legacy(st):
            st.pop("permission_read_only")
            st["permission"] = "unattended"
            st["host_permission"] = "unattended"
        state.mutate(u.name, legacy)
        shown = units.show(self.ctx, u.name)["unit"]["permissions"]
        self.assertEqual(shown["mode"], "ask")
        self.assertTrue(shown["read_only"])
        self.assertFalse(shown["matches_host"])

    def test_runtime_free_runner_and_declaring_framework_directory(self):
        with mock.patch("airship.runtimes.get", side_effect=AssertionError("runner has no runtime")):
            u = self.launch(kind="runner", role="lane", run="/tmp/runner.py",
                            worktree={"runtime_none": True, "framework_dir": "/tmp/declaring"})
        self.assertIsNone(u.runtime)
        self.assertIn("AIRSHIP_FRAMEWORK_DIR=/tmp/declaring", (paths.unit_dir(u.name) / "launch.sh").read_text())

    def test_dependency_failure_refuses_before_creating_unit(self):
        with mock.patch.object(util, "run", return_value=util.Proc(1, "", "unavailable")):
            self.assertCode("requirement_missing", self.launch, worktree={"requires": {"commands": {
                "tool": {"check": ["tool", "check"], "remedy": "install tool"}}}})
        self.assertEqual(state.names(), [])

    def test_boolean_refresh_serializes_and_observes(self):
        u = self.launch()
        state.update(u.name, refresh=True)
        _, pv, _, _ = units._snapshot(u.name)
        activity.unit_activity(u, pv, state.get(u.name), [])
        self.assertEqual(status.unit_json(u, Activity("idle"), Observation())["refresh"]["phase"], "")

    def test_delivery_claim_and_move_lease_are_mutually_exclusive(self):
        u = self.launch()
        claimed = delivery.claim(u.name)
        self.assertCode("busy", state.lease, u.name, "move-id", "source", "quiesce")
        self.assertIsNone(state.leased(u.name))
        delivery.revert(u.name, claimed)
        state.lease(u.name, "move-id", "source", "quiesce")
        self.assertCode("unit_moving", delivery.claim, u.name)

    def test_oneshot_enters_destination_hold_before_runtime_launch(self):
        u = self.launch(kind="runner", role="lane", run="/tmp/runner.py")
        self.ctx.set("caller", Caller(kind="unit", unit=u.name))
        with mock.patch("airship.moves.api._exec_hold", return_value=75) as hold:
            self.assertCode("move_cancelled", oneshot.run, self.ctx, {"prompt": "work"})
        hold.assert_called_once_with(u.name)

    def test_context_only_handoff_runtime_setting_applies_without_restart(self):
        u = self.launch(model="stub-small")
        self.rt.caps = dataclasses.replace(self.rt.caps, refresh_mode="handoff")
        args = argparse.Namespace(target=u.name, model=None, effort=None, ctx_limit="100k", apply="idle")
        with mock.patch.object(units, "restart") as restart:
            result = units.cmd_set(self.ctx, args)
        restart.assert_not_called()
        self.assertEqual(result["apply"], "now")
        self.assertEqual(state.get(u.name)["ctx_limit"], 100000)
        self.assertEqual(state.get(u.name)["ctx_window"], 200000)
        self.assertEqual(store.read_json(paths.unit_dir(u.name) / "spec.json")["ctx_limit"], 100000)

    def test_unmanaged_preflight_does_not_adopt_or_write_unit_state(self):
        row = self.foreign_pane()
        before = state.names()
        with mock.patch.object(facts.freeze, "containers", return_value=[]), mock.patch.object(facts.freeze, "_shared_stack", return_value=[]):
            result = facts.source_facts(self.ctx, "default:" + row.pane_id, {})
        self.assertTrue(result["unit"]["exists"])
        self.assertEqual(result["spec"]["adopt_from"], "default:" + row.pane_id)
        self.assertEqual(state.names(), before)
        self.assertNotIn("unit", self.foreign.pane(row.pane_id).tags)


class TestHookBoundaries(InboxCase):
    def test_internal_refresh_bypasses_only_refresh_phase(self):
        state.update("planner", phase="reinject", refresh=True)
        observed = []
        def ready(pv, st, obs):
            observed.append(st)
            return "refreshing" if st.get("phase") or st.get("refresh") else ""
        with mock.patch.object(self.rt, "ready_for_input", side_effect=ready):
            delivery._send_internal("planner", "resume")
        self.assertFalse(observed[-1]["phase"])
        self.assertFalse(observed[-1]["refresh"])
        self.assertEqual(state.get("planner")["phase"], "reinject")

    def test_hooks_follow_renamed_unit_alias_and_keep_session_fence(self):
        state.rename("planner", "renamed")
        state.update("renamed", aliases=["planner"])
        with mock.patch.dict(os.environ, AIRSHIP_UNIT="planner"):
            hooks.handle("fake", "UserPromptSubmit", {"session_id": "wrong"})
            self.assertNotIn("submitted_at", state.get("renamed"))
            hooks.handle("fake", "UserPromptSubmit", {"session_id": "sid"})
        self.assertEqual(state.get("renamed")["submitted_at"], util.now_f())

    def test_leased_destination_records_receipts_and_source_records_freeze(self):
        state.lease("planner", "move-id", "dest", "verify")
        with mock.patch.dict(os.environ, AIRSHIP_UNIT="planner"):
            hooks.handle("fake", "SessionStart", {"session_id": "sid", "source": "resume"})
            hooks.handle("fake", "UserPromptSubmit", {"session_id": "sid"})
        self.assertEqual(state.get("planner")["session_start_at"], util.now_f())
        self.assertEqual(state.get("planner")["submitted_at"], util.now_f())
        state.release_lease("planner")
        state.lease("planner", "move-id", "source", "freeze")
        with mock.patch.dict(os.environ, AIRSHIP_UNIT="planner"):
            hooks.handle("fake", "SessionEnd", {"session_id": "sid"})
        self.assertEqual(state.get("planner")["state"], "frozen")


class TestConfigBoundaries(HomeTest):
    def test_notify_desktop_boolean_and_host_overlay(self):
        for value in (False, True, "auto"):
            self.assertEqual(config.validate({"notify": {"desktop": value},
                "hosts": {"local": {"notify": {"desktop": value}}}}), [])
        self.assertTrue(config.validate({"notify": {"desktop": "invalid"}}))

    def test_nondefault_home_uses_distinct_socket_unless_explicit(self):
        cfg = config.Config(raw={})
        own = config.resolved(cfg)["tmux"]["socket"]
        self.assertNotEqual(own, "airship")
        with mock.patch.dict(os.environ, AIRSHIP_HOME=str(self.root / "other")):
            self.assertNotEqual(config.resolved(cfg)["tmux"]["socket"], own)
        cfg.raw["tmux"] = {"socket": "chosen"}
        self.assertEqual(config.resolved(cfg)["tmux"]["socket"], "chosen")

    def test_permission_apply_mode_survives_worker_push_and_notifies_once(self):
        cfg = config.Config(raw={"self": "controller", "framework": "none", "hosts": {
            "controller": {}, "worker": {"permissions": {"mode": "auto", "changed_at": 100}}}})
        doc = inventory.host_doc(cfg, "worker")
        doc["permissions_apply"] = "now"
        doc["digest"] = config._digest(doc)
        from airship.core import notify, permissions
        with mock.patch.object(permissions, "_apply_pending") as apply, mock.patch.object(units, "list_units", return_value=[]), mock.patch.object(notify, "_desktop") as desktop, mock.patch.object(notify, "_command") as command:
            result = main.dispatch(["_host", "apply"], {"cfg": cfg, "caller": Caller(), "stdin": io.BytesIO(json.dumps(doc).encode())})
            self.assertTrue(result.ok, result.error)
            self.assertEqual(apply.call_args.args[-1], "now")
            again = main.dispatch(["_host", "apply"], {"caller": Caller(), "stdin": io.BytesIO(json.dumps(doc).encode())})
            self.assertTrue(again.ok, again.error)
        self.assertEqual(desktop.call_count, 1)
        self.assertEqual(command.call_count, 1)
        self.assertEqual(len(store.read_jsonl(paths.events_file())), 1)

    def test_resolved_caller_is_serialized_for_remote_transport(self):
        identity = Caller(kind="unit", unit="worker", host="desk", client="app")
        def handler(ctx, args):
            return {"command": transport.ssh_argv(ctx.cfg, "box-a", ["status"])[-1]}
        with mock.patch.object(main, "resolve_handler", return_value=handler):
            result = main.dispatch(["version"], {"cfg": self.cfg, "caller": identity})
        import shlex
        forwarded = shlex.split(result.data["command"])
        data = json.loads(next(v.split("=", 1)[1] for v in forwarded if v.startswith("AIRSHIP_CALLER=")))
        self.assertEqual(data["unit"], "worker")
        self.assertEqual(data["client"], "app")

    def test_preflight_read_failures_do_not_enter_mutation_retry_window(self):
        failed = Envelope(command="_move", host="box-a", ok=False, error=errors.unreachable("offline").to_json())
        args = argparse.Namespace(target="box-a:worker", to="desk")
        with mock.patch.object(transport, "call", return_value=failed), mock.patch.object(util, "sleep", side_effect=AssertionError("preflight must fail immediately")):
            with self.assertRaises(errors.AirshipError) as caught:
                driver._preflight(self.ctx, args, "move-id")
        self.assertEqual(caught.exception.kind, "unreachable")

    def test_local_byte_stream_endpoints_never_spawn_cli(self):
        previous = transport.local_dispatch()
        self.addCleanup(transport.set_local_dispatch, previous)
        binary = bytes(range(256)) * 400
        def dispatch(argv, overrides):
            if argv[0] == "send":
                overrides["stdout"].write(binary)
                return Envelope("send", "desk", data={})
            return Envelope("recv", "desk", data={"bytes": overrides["stdin"].read()})
        transport.set_local_dispatch(dispatch)
        with mock.patch.object(transport.subprocess, "Popen", side_effect=AssertionError("local endpoints are in process")):
            source, dest = transport.pipe(self.cfg, "desk", ["send"], "desk", ["recv"])
        self.assertTrue(source.ok)
        self.assertEqual(dest.data["bytes"], binary)

    def test_dependency_jobs_use_the_supplied_environment(self):
        jobs = [{"id": "probe", "argv": ["probe"], "env": {"JOB_PROBE": "set"}}]
        with mock.patch.object(util, "run", return_value=util.Proc(0, "ok", "")) as run:
            result = deps.run(jobs, str(self.root))
        self.assertTrue(result[0]["ok"])
        self.assertEqual(run.call_args.kwargs["env"]["JOB_PROBE"], "set")

    def test_rehydration_runs_frozen_manifest_jobs_at_the_landed_root(self):
        manifest = {"workspace": {"deps": [{"id": "frozen", "argv": ["tool"], "dir": "subdir"}]}}
        rec = {"id": "move-id", "source": "source", "to": "dest", "name": "worker", "root": str(self.root), "cwd": str(self.root / "subdir"), "opts": {}, "spec": {}}
        self.ctx.set("fw", __import__("airship.framework.model", fromlist=["Framework"]).Framework.none())
        with mock.patch.object(deps, "plan", side_effect=AssertionError("must use frozen jobs")), mock.patch.object(deps, "run", return_value=[]) as run:
            hostops._rehydrate(self.ctx, rec, manifest)
        self.assertEqual(run.call_args.args[1], str(self.root))
        self.assertEqual(run.call_args.args[0][0]["id"], "frozen")
        self.assertEqual(run.call_args.args[0][0]["env"]["AIRSHIP_MOVE_FROM"], "source")


class TestAccessBoundaries(_RuntimeTest):
    def test_exec_resolved_permissions_matrix(self):
        for adapter in (Claude(), Codex()):
            for host_mode in ("ask", "auto", "unattended"):
                for read in (False, True):
                    for resume in (False, True):
                        with self.subTest(runtime=adapter.name, host_mode=host_mode, read=read, resume=resume), mock.patch.object(adapter, "probe", return_value={"permission_modes": True, "permission_prompts": True, "approve_for_me": True}):
                            mode, allow = permissions.resolve_launch(host_mode, None, {"access": "read"} if read else {})
                            spec = LaunchSpec(unit="sample", role="lane", unit_dir=str(self.root / "unit"), cwd=str(self.root),
                                mode="exec", permission=mode, resume_id="session-one" if resume else None,
                                env={"AIRSHIP_ACCESS": allow.get("access", "write")})
                            plan = adapter.resume(spec) if resume else adapter.launch(spec)
                            narrowed = read and host_mode != "unattended"
                            if adapter.name == "claude":
                                self.assertEqual("--dangerously-skip-permissions" in plan.argv, mode == "unattended")
                                self.assertEqual("--disallowedTools" in plan.argv, narrowed)
                                if mode != "unattended":
                                    self.assertEqual(plan.argv[plan.argv.index("--permission-mode") + 1], "auto" if mode == "auto" else "dontAsk")
                            else:
                                self.assertEqual("--dangerously-bypass-approvals-and-sandbox" in plan.argv, mode == "unattended")
                                self.assertEqual('sandbox_mode="read-only"' in plan.argv, narrowed)
                                if narrowed:
                                    self.assertIn('approval_policy="never"', plan.argv)
                                elif mode == "ask" or (mode == "auto" and resume):
                                    self.assertIn('sandbox_mode="workspace-write"', plan.argv)
                                    self.assertIn('approval_policy="never"', plan.argv)
                                elif mode == "auto":
                                    self.assertIn("--approve-for-me", plan.argv)

    def test_unattended_ignores_role_narrowing_but_keeps_write_dirs(self):
        role = {"access": "read", "bash": ["git"], "write_dirs": ["/tmp/work"]}
        mode, allow = permissions.resolve_launch("unattended", None, role)
        self.assertEqual(mode, "unattended")
        self.assertEqual(allow, {"write_dirs": ["/tmp/work"]})
        # A unit that asks for ask mode on an unattended host gets the role narrowing.
        mode, allow = permissions.resolve_launch("unattended", "ask", role)
        self.assertEqual(mode, "ask")
        self.assertEqual(allow, role)

    def test_claude_read_access_removes_write_tools_and_bypass(self):
        plan = Claude().launch(LaunchSpec(unit="sample", role="lane", unit_dir=str(self.root / "unit"), cwd=str(self.root),
            mode="exec", permission="ask", env={"AIRSHIP_ACCESS": "read"}))
        self.assertNotIn("--dangerously-skip-permissions", plan.argv)
        tools = plan.argv[plan.argv.index("--allowedTools") + 1:]
        self.assertNotIn("Edit", tools)
        self.assertNotIn("Write", tools)
        self.assertIn("--disallowedTools", plan.argv)

    def test_codex_read_access_never_uses_a_write_sandbox(self):
        plan = Codex().launch(LaunchSpec(unit="sample", role="lane", unit_dir=str(self.root / "unit"), cwd=str(self.root),
            mode="exec", permission="ask", env={"AIRSHIP_ACCESS": "read"}))
        self.assertIn('sandbox_mode="read-only"', plan.argv)
        self.assertNotIn("--dangerously-bypass-approvals-and-sandbox", plan.argv)
        self.assertNotIn('sandbox_mode="workspace-write"', plan.argv)
