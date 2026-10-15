"""Host CAS, autonomous jobs, launch recovery and exec holds without real processes."""
import os
from pathlib import Path
import tempfile
import unittest
from types import SimpleNamespace
from unittest import mock

from airship import errors, paths, store
from airship.config import Config
from airship.context import Ctx
from airship.core import state
from airship.model import Check, Unit
from airship.moves import hostops, records
from tests.fakes import FakeClock, FakeRuntime, FakeServer

MID = "mv-20300101T000000-worker-a1b2"


class TestHostOps(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.env = mock.patch.dict(os.environ, AIRSHIP_HOME=self.tmp.name)
        self.env.start()
        self.addCleanup(self.env.stop)
        self.clock = FakeClock()
        self.cm = self.clock.installed()
        self.cm.__enter__()
        self.addCleanup(self.cm.__exit__, None, None, None)
        self.ctx = Ctx(cfg=Config(), host_id="box-b")
        self.server = FakeServer()
        self.server.ensure()
        self.row = self.server.new_session("worker", ["fake-agent"], cwd=self.tmp.name)
        self.server.screens[self.row.pane_id] = "> "
        self.u = Unit(name="worker", host="box-b", role="agent", runtime="fake", pane_id=self.row.pane_id,
                      pane_pid=self.row.pane_pid, target=self.row.target, dir=self.tmp.name, session_id="same-session")
        self.rt = FakeRuntime()
        from airship import runtimes
        self.runtime_patch = mock.patch.object(runtimes, "get", return_value=self.rt)
        self.runtime_patch.start()
        self.addCleanup(self.runtime_patch.stop)
        self.stack = __import__("contextlib").ExitStack()
        self.addCleanup(self.stack.close)
        for target, value in (("_runtime", self.rt), ("units.find", self.u), ("tmux.managed", self.server)):
            parts = target.split(".")
            owner = hostops if len(parts) == 1 else getattr(hostops, parts[0])
            self.stack.enter_context(mock.patch.object(owner, parts[-1], return_value=value))
        self.stack.enter_context(mock.patch.object(hostops.procs, "proc_table", return_value=[]))
        self.stack.enter_context(mock.patch.object(hostops.placement, "release_reservation"))
        self.stack.enter_context(mock.patch.object(hostops.workspace, "abort", return_value={}))
        self.stack.enter_context(mock.patch.object(hostops.decisions, "unpark"))
        self.spec = {"name": "worker", "runtime": "fake", "role": "agent", "session_id": "same-session", "cwd": self.tmp.name}

    def rec(self, side, phase, **kw):
        rec = records._new(MID, side, phase, name="worker", unit="worker", source="box-a", to="box-b",
                           spec=self.spec, created=[], **kw)
        records.save(MID, side, rec)
        return rec

    def test_fence_cas_and_replay(self):
        self.rec("src", "snapshotted")
        self.assertEqual(hostops.run_op(self.ctx, "fence", MID, {})["state"], "committing")
        self.assertEqual(hostops.run_op(self.ctx, "fence", MID, {})["state"], "committing")
        self.rec("src", "rolled_back")
        with self.assertRaises(errors.AirshipError):
            hostops.run_op(self.ctx, "fence", MID, {})

    def test_cancel_before_freeze_only(self):
        self.rec("src", "leased")
        self.assertEqual(hostops.run_op(self.ctx, "cancel", MID, {})["state"], "cancelled")
        self.rec("src", "quiescing", freeze_intent_at=self.clock.time())
        with self.assertRaises(errors.AirshipError):
            hostops.run_op(self.ctx, "cancel", MID, {})
        self.rec("src", "frozen")
        with self.assertRaises(errors.AirshipError):
            hostops.run_op(self.ctx, "cancel", MID, {})

    def test_commit_without_fence_cannot_launch(self):
        self.rec("dst", "prepared")
        with mock.patch.object(hostops, "_start") as launch:
            with self.assertRaises(errors.AirshipError):
                hostops.run_op(self.ctx, "commit", MID, {"job": True})
            launch.assert_not_called()
        self.assertEqual(records.load(MID, "dst")["state"], "aborted")

    def test_commit_verifies_before_prompt_and_replays(self):
        self.rec("dst", "prepared", fence={"id": MID, "state": "committing"},
                 manifest={"session": {"id": "same-session", "strategy": "resume"}})
        state.update("worker", role="agent", pane_id=self.row.pane_id)
        self.row.tags["move"] = MID
        def ready(pv, st, obs):
            if st.get("move"):
                return "moving"
            self.assertNotIn("move", pv.row.tags)
            self.assertFalse(st.get("move"))
            self.assertEqual(state.get("worker")["move"]["id"], MID)
            return ""
        with mock.patch.object(hostops, "_start", return_value=self.u), \
                mock.patch.object(self.rt, "ready_for_input", side_effect=ready), \
                mock.patch.object(hostops.prompt, "resume_prompt", return_value="continue"):
            result = hostops.run_op(self.ctx, "commit", MID, {"job": True})
            self.assertEqual(result["state"], "live")
            self.assertEqual(self.server.sent, [(self.row.pane_id, "continue")])
            self.assertIn("move:" + MID + ":go", state.get("worker")["move_delivered"])
            hostops.run_op(self.ctx, "commit", MID, {"job": True})
            self.assertEqual(len(self.server.sent), 1)

    def test_native_verify_fault_aborts_before_go_and_is_test_only(self):
        for enabled in (False, True):
            self.server.sent.clear()
            with self.subTest(enabled=enabled), mock.patch.dict(os.environ, {
                    "AIRSHIP_TEST": "1" if enabled else "0", "AIRSHIP_MOVE_FAULT": "verify:fail"}):
                self.rec("dst", "prepared", fence={"id": MID, "state": "committing"},
                         manifest={"session": {"id": "same-session", "strategy": "resume"}})
                state.update("worker", role="agent", pane_id=self.row.pane_id)
                with mock.patch.object(hostops, "_start", return_value=self.u):
                    if enabled:
                        with self.assertRaises(errors.AirshipError):
                            hostops.run_op(self.ctx, "commit", MID, {"job": True})
                        self.assertEqual(records.load(MID, "dst")["state"], "aborted")
                        self.assertFalse(self.server.sent)
                    else:
                        self.assertEqual(hostops.run_op(self.ctx, "commit", MID, {"job": True})["state"], "live")

    def test_crash_after_launch_recovers_same_pane(self):
        self.rec("dst", "starting", fence={"id": MID, "state": "committing"}, resumed_at=self.clock.time(),
                 manifest={"session": {"id": "same-session", "strategy": "resume"}})
        state.update("worker", role="agent", pane_id=self.row.pane_id, settings={"move_id": MID})
        with mock.patch.object(hostops, "_start") as start, \
                mock.patch.object(hostops.prompt, "resume_prompt", return_value="continue"):
            self.assertEqual(hostops.run_op(self.ctx, "commit", MID, {"job": True})["state"], "live")
            start.assert_not_called()

    def test_crash_after_prompt_send_does_not_send_twice(self):
        rec = self.rec("dst", "verified", fence={"id": MID, "state": "committing"}, go_attempt_at=self.clock.time())
        state.update("worker", role="agent", pane_id=self.row.pane_id)
        with mock.patch.object(hostops.prompt, "resume_prompt", return_value="continue"):
            self.assertEqual(hostops.run_op(self.ctx, "commit", MID, {"job": True})["state"], "live")
        self.assertEqual(self.server.sent, [])

    def test_unconfirmed_submission_stays_past_commit_point(self):
        self.rec("dst", "verified", fence={"id": MID, "state": "committing"}, go_attempt_at=self.clock.time())
        state.update("worker", role="agent", pane_id=self.row.pane_id)
        with mock.patch.object(self.rt, "submitted", return_value=False), \
                mock.patch.object(hostops.prompt, "resume_prompt", return_value="continue"):
            with self.assertRaises(errors.AirshipError) as ex:
                hostops.run_op(self.ctx, "commit", MID, {"job": True})
        self.assertEqual(ex.exception.exit_code, 12)
        self.assertEqual(records.load(MID, "dst")["state"], "verified")
        self.assertEqual(self.server.sent, [])

    def test_blocking_screen_aborts_autonomously(self):
        self.rec("dst", "prepared", fence={"id": MID, "state": "committing"})
        state.update("worker", role="agent", pane_id=self.row.pane_id)
        self.server.screens[self.row.pane_id] = "Please log in"
        with mock.patch.object(hostops, "_start", return_value=self.u):
            with self.assertRaises(errors.AirshipError):
                hostops.run_op(self.ctx, "commit", MID, {"job": True})
        rec = records.load(MID, "dst")
        self.assertEqual(rec["state"], "aborted")
        self.assertTrue(rec["abort_complete"])
        self.assertIsNone(self.server.pane(self.row.pane_id))

    def test_verified_destination_never_aborts(self):
        for phase in ("verified", "live", "committed"):
            self.rec("dst", phase)
            with self.assertRaises(errors.AirshipError):
                hostops.run_op(self.ctx, "abort", MID, {})
            self.assertIsNotNone(self.server.pane(self.row.pane_id))

    def test_abort_recovers_pane_before_record_write(self):
        self.rec("dst", "starting")
        state.update("worker", role="agent", pane_id=self.row.pane_id, settings={"move_id": MID})
        rec = hostops.run_op(self.ctx, "abort", MID, {})
        self.assertTrue(rec["abort_complete"])
        self.assertIsNone(self.server.pane(self.row.pane_id))
        self.assertIsNone(state.get("worker"))
        hostops.run_op(self.ctx, "abort", MID, {})

    def test_abort_survivor_prevents_acknowledgement(self):
        self.rec("dst", "starting", pane=self.row.pane_id)
        with mock.patch.object(hostops.freeze, "kill_and_confirm", return_value=[42]):
            with self.assertRaises(errors.AirshipError):
                hostops.run_op(self.ctx, "abort", MID, {})
        self.assertFalse(records.load(MID, "dst").get("abort_complete", False))

    def test_release_needs_verified_proof(self):
        self.rec("src", "committing")
        for proof in ({}, {"id": MID, "state": "starting"}, {"id": "other", "state": "live"}):
            with self.assertRaises(errors.AirshipError):
                hostops.run_op(self.ctx, "release", MID, {"dest": proof})
        self.assertEqual(records.load(MID, "src")["state"], "committing")

    def test_rollback_needs_confirmed_abort_after_fence(self):
        self.rec("src", "committing")
        with mock.patch.object(hostops, "_start") as start:
            with self.assertRaises(errors.AirshipError):
                hostops.run_op(self.ctx, "rollback", MID, {})
            start.assert_not_called()

    def test_rollback_reconstruction_is_idempotent(self):
        self.rec("src", "snapshotted")
        with mock.patch.object(hostops, "_start", return_value=self.u) as start:
            self.assertEqual(hostops.run_op(self.ctx, "rollback", MID, {})["state"], "rolled_back")
            self.assertEqual(hostops.run_op(self.ctx, "rollback", MID, {})["state"], "rolled_back")
            self.assertEqual(start.call_count, 1)

    def test_rollback_recovers_launch_before_record_write(self):
        self.rec("src", "rolling_back")
        state.update("worker", pane_id=self.row.pane_id, settings={"move_rollback": MID})
        with mock.patch.object(hostops, "_start") as start:
            self.assertEqual(hostops.run_op(self.ctx, "rollback", MID, {})["state"], "rolled_back")
            start.assert_not_called()

    def test_exec_hold_finds_record_before_pane_lease(self):
        self.rec("dst", "starting")
        real_sleep = self.clock.sleep
        def go(seconds):
            real_sleep(seconds)
            rec = records.load(MID, "dst")
            rec["state"] = "live"
            records.save(MID, "dst", rec)
        with mock.patch.object(hostops.util, "sleep", side_effect=go):
            self.assertEqual(hostops.exec_hold("worker"), 0)
        self.assertTrue(state.get("worker")["exec_held_at"])
        self.assertEqual(store.read_json(paths.unit_dir("worker") / "exec.json", {}), {})

    def test_exec_hold_aborted(self):
        self.rec("dst", "aborted")
        self.assertEqual(hostops.exec_hold("worker"), 75)
        self.assertEqual(hostops.exec_hold("unrelated"), 0)

    def test_created_ledger_persisted_before_mutation(self):
        rec = self.rec("dst", "staged")
        rec["created"] = hostops._Created([], rec)
        rec["created"].append({"kind": "dir", "path": "new"})
        self.assertEqual(records.load(MID, "dst")["created"], [{"kind": "dir", "path": "new"}])

    def test_start_uses_destination_policy_and_idle_resume(self):
        rec = self.rec("dst", "prepared", manifest={"session": {"id": "same-session", "strategy": "resume"}})
        rec["spec"]["permission"] = "unattended"
        with mock.patch.object(hostops.units, "start", return_value=self.u) as start:
            hostops._start(self.ctx, rec)
        spec = start.call_args.args[1]
        self.assertIsNone(spec.permission)
        self.assertIsNone(spec.prompt)
        self.assertEqual(start.call_args.kwargs, {"resume": "same-session", "prompt": None})

    def test_invalid_cli_payloads(self):
        for payload in ("{", "[]", "null"):
            with self.assertRaises(errors.AirshipError):
                hostops.cmd__move(self.ctx, SimpleNamespace(op="show", id=MID, rest=[payload]))

    def test_reconciliation_needs_operator_answer(self):
        self.rec("src", "rolled_back", forced_dest_down="box-b")
        with self.assertRaises(errors.AirshipError) as ex:
            hostops.run_op(self.ctx, "finalize", MID, {"reconcile": {"decision": {}}})
        self.assertEqual(ex.exception.code, "operator_only")

    def test_reconciliation_salvages_losing_copy_before_removing_pane(self):
        rec = self.rec("src", "rolled_back", forced_dest_down="box-b")
        decision = {"id": "d-123456abcdef", "asker": {"kind": "core", "label": "moves"},
                    "context": MID, "status": "answered", "answer": "Keep box-a", "answered_by": {"kind": "operator"}}
        state.update("worker", role="agent", runtime="fake", pane_id=self.row.pane_id)
        args = {"decision": decision, "keep": "box-a", "source_record": rec}
        with mock.patch.object(hostops.freeze, "classify", return_value={"agent": [], "children": [], "hard_wait": []}), \
                mock.patch.object(hostops.workspace, "snapshot", return_value={"source_stopped_at": self.clock.time(), "workspace": {"mode": "dir"}}), \
                mock.patch.object(hostops.history, "records", return_value=[]), mock.patch.object(hostops.history, "archive"):
            result = hostops.run_op(self.ctx, "finalize", MID, {"reconcile": args})
        self.assertTrue(result["reconciled"]["stopped"])
        self.assertTrue((paths.move_file(MID, ".salvage") / "manifest.json").is_file())
        self.assertIsNone(state.get("worker"))
        self.assertIsNone(self.server.pane(self.row.pane_id))
        self.assertTrue(Path(self.tmp.name).exists())

    def test_concurrent_fence_and_rollback_have_one_winner(self):
        import threading
        from concurrent.futures import ThreadPoolExecutor
        self.rec("src", "snapshotted")
        barrier = threading.Barrier(2)
        def action(op):
            barrier.wait()
            try:
                return hostops.run_op(self.ctx, op, MID, {})["state"]
            except errors.AirshipError:
                return "refused"
        with mock.patch.object(hostops, "_start", return_value=self.u), ThreadPoolExecutor(max_workers=2) as pool:
            futures = [pool.submit(action, op) for op in ("fence", "rollback")]
            results = [f.result() for f in futures]
        self.assertEqual(results.count("refused"), 1)
        self.assertIn(records.load(MID, "src")["state"], ("rolled_back", "committing"))

    def test_late_commit_after_abort_cannot_start(self):
        self.rec("dst", "aborted", abort_complete=True)
        with mock.patch.object(hostops, "_start") as start:
            with self.assertRaises(errors.AirshipError):
                hostops.run_op(self.ctx, "commit", MID, {"fence": {"id": MID, "state": "committing"}})
            start.assert_not_called()

    def test_cancel_tombstone_wins_before_export_exists(self):
        args = {"unit": "worker", "to": "box-b", "spec": self.spec}
        rec = hostops.run_op(self.ctx, "cancel", MID, args)
        self.assertEqual(rec["state"], "cancelled")
        with mock.patch.object(hostops.util, "spawn_detached") as spawn:
            with self.assertRaises(errors.AirshipError):
                hostops.run_op(self.ctx, "export", MID, args)
            spawn.assert_not_called()

    def test_verified_destination_reboot_restarts_same_session(self):
        rec = self.rec("dst", "verified", pane=self.row.pane_id, fence={"id": MID, "state": "committing"},
                       manifest={"session": {"id": "same-session", "strategy": "resume"}})
        self.row.pane_dead = True
        state.update("worker", role="agent", pane_id=self.row.pane_id, settings={"move_id": MID}, outbox=[{"text": "pending"}])
        def start(ctx, record):
            row = self.server.new_session("worker", ["fake-agent"], cwd=self.tmp.name)
            self.server.screens[row.pane_id] = "> "
            self.u.pane_id, self.u.pane_pid, self.u.target = row.pane_id, row.pane_pid, row.target
            state.update("worker", role="agent", pane_id=row.pane_id)
            return self.u
        with mock.patch.object(hostops, "_start", side_effect=start) as launch, \
                mock.patch.object(hostops.prompt, "resume_prompt", return_value="continue"):
            self.assertEqual(hostops.run_op(self.ctx, "commit", MID, {"job": True})["state"], "live")
            launch.assert_called_once()
        self.assertEqual(state.get("worker")["outbox"], [{"text": "pending"}])

    def test_dry_run_internal_job_never_spawns(self):
        self.ctx.dry_run = True
        with mock.patch.object(hostops.util, "spawn_detached") as spawn:
            self.assertTrue(hostops.run_op(self.ctx, "export", MID, {"unit": "worker", "to": "box-b"})["dry_run"])
            spawn.assert_not_called()
        self.assertEqual(records._ids(), [])

    def test_repeated_receive_cannot_replace_manifest_identity(self):
        self.rec("dst", "prepared", manifest_sha256="original")
        with self.assertRaises(errors.AirshipError), mock.patch.object(hostops.stream, "recv") as receive:
            hostops.run_op(self.ctx, "recv", MID, {"manifest_sha256": "different"})
        receive.assert_not_called()
        self.assertEqual(records.load(MID, "dst")["manifest_sha256"], "original")

    def test_partial_freeze_cannot_restart_with_surviving_processes(self):
        self.rec("src", "quiescing", freeze_intent_at=self.clock.time())
        state.update("worker", pane_id=self.row.pane_id, pane_pid=self.row.pane_pid)
        with mock.patch.object(hostops.freeze, "classify", return_value={"agent": [42]}), \
                mock.patch.object(hostops.freeze, "kill_and_confirm", return_value=[42]), \
                mock.patch.object(hostops, "_start") as start:
            with self.assertRaises(errors.AirshipError) as exc:
                hostops.run_op(self.ctx, "rollback", MID, {})
            self.assertEqual(exc.exception.exit_code, 11)
            start.assert_not_called()
        self.assertEqual(records.load(MID, "src")["state"], "rolling_back")

    def test_command_go_recovers_launch_before_receipt(self):
        self.spec.update(kind="command", runtime=None, argv=["task"])
        self.rec("dst", "verified", command_deferred=True, fence={"id": MID, "state": "committing"})
        state.update("worker", pane_id=self.row.pane_id, settings={"move_id": MID})
        with mock.patch.object(hostops, "_start") as start:
            result = hostops.run_op(self.ctx, "commit", MID, {"job": True})
            self.assertEqual(result["state"], "live")
            start.assert_not_called()
        self.assertEqual(state.get("worker")["origin"], "moved")

    def test_runner_launch_preserves_carried_task(self):
        task = paths.unit_dir("worker") / "prompts" / "task.md"
        store.write_text(task, "original task")
        self.spec.update(kind="runner", prompt_file=str(task))
        rec = self.rec("dst", "prepared")
        with mock.patch.object(hostops.units, "start", return_value=self.u) as start:
            hostops._start(self.ctx, rec)
        self.assertEqual(start.call_args.args[1].prompt_file, str(task))

    def test_owned_landing_metadata_survives_launch(self):
        rec = self.rec("dst", "prepared")
        rec.update(branch="airship/worker", created=[{"kind": "worktree", "path": "workspace"},
                    {"kind": "branch", "name": "airship/worker"}])
        state.update("worker", role="agent", owns_worktree=False)
        with mock.patch.object(hostops.units, "start", return_value=self.u):
            hostops._start(self.ctx, rec)
        for metadata in (state.get("worker"), store.read_json(paths.unit_dir("worker") / "spec.json")):
            self.assertTrue(metadata["owns_worktree"])
            self.assertEqual(metadata["branch_created"], "airship/worker")

    def test_old_move_does_not_block_a_new_runner_with_the_same_name(self):
        self.rec("dst", "aborted", abort_complete=True)
        state.update("worker", role="lane", kind="runner", settings={})
        self.assertEqual(hostops.exec_hold("worker"), 0)

    def test_old_record_does_not_touch_a_new_moves_lease(self):
        rec = self.rec("dst", "aborted", abort_complete=True)
        state.update("worker", role="agent", pane_id=self.row.pane_id)
        state.lease("worker", "mv-20300101T000001-worker-b2c3", "dest", "start")
        hostops._persist(rec)
        self.assertEqual(state.leased("worker")["move_id"], "mv-20300101T000001-worker-b2c3")

    def test_handoff_destination_does_not_change_rollback_session(self):
        self.spec["resume_id"] = "older-session"
        rec = self.rec("src", "frozen", manifest={"session": {"id": "same-session", "strategy": "handoff"}})
        with mock.patch.object(hostops.units, "start", return_value=self.u) as launch:
            hostops._start(self.ctx, rec, rollback=True)
        self.assertEqual(launch.call_args.kwargs["resume"], "same-session")

    def test_handoff_does_not_accidentally_resume_old_spec_id(self):
        self.spec["resume_id"] = "older-session"
        rec = self.rec("dst", "prepared", manifest={"session": {"id": "same-session", "strategy": "handoff"}})
        with mock.patch.object(hostops.units, "start", return_value=self.u) as launch:
            hostops._start(self.ctx, rec)
        self.assertIsNone(launch.call_args.kwargs["resume"])
        self.assertIsNone(launch.call_args.args[1].resume_id)

    def test_reserve_refuses_name_held_by_another_move(self):
        with mock.patch.object(hostops.placement, "_reservations", return_value=[{"name": "worker", "move_id": "other"}]), \
                mock.patch.object(hostops.placement, "reserve") as reserve:
            with self.assertRaises(errors.AirshipError) as exc:
                hostops.run_op(self.ctx, "reserve", MID, {"source": "box-a", "spec": self.spec})
            self.assertEqual(exc.exception.exit_code, 6)
            reserve.assert_not_called()
        self.assertIsNone(records.load(MID, "dst"))

    def test_rollback_remedy_is_part_of_the_source_prompt(self):
        self.rec("src", "frozen")
        with mock.patch.object(hostops.units, "start", return_value=self.u) as launch:
            hostops.run_op(self.ctx, "rollback", MID, {"failed_phase": "verify",
                "error": errors.refused("destination needs login", "preflight_failed").to_json(),
                "hint": "log in on the destination"})
        text = launch.call_args.kwargs["prompt"]
        self.assertIn("failed at verify", text)
        self.assertIn("destination needs login", text)
        self.assertIn("log in on the destination", text)

    def test_fast_check_does_not_discount_a_reservation_twice(self):
        facts = {"dest": {"capacity": {"reserved": 1, "heavy_used": 1}}}
        with mock.patch.object(hostops.facts, "dest_facts", return_value=facts), \
                mock.patch.object(hostops.checks, "run_dest", return_value=[]), \
                mock.patch.object(hostops.placement, "_reservations", return_value=[{"move_id": MID, "weight": "heavy"}]):
            result = hostops.run_op(self.ctx, "check-dest", MID, {"spec": self.spec, "opts": {"move_id": MID}})
        self.assertEqual(result["facts"]["dest"]["capacity"]["reserved"], 1)
        self.assertEqual(result["facts"]["dest"]["capacity"]["heavy_used"], 1)

    def test_failed_job_spawn_is_durable_and_recoverable(self):
        self.rec("src", "leased")
        with mock.patch.object(hostops.util, "spawn_detached", side_effect=OSError("process limit")):
            result = hostops.run_op(self.ctx, "export", MID, {})
        self.assertEqual(result["job_status"], "failed")
        self.assertEqual(result["state"], "leased")
        self.assertIn("process limit", records.load(MID, "src")["error"]["message"])

    def test_prepare_uses_the_source_dependency_plan_at_workspace_root(self):
        self.rec("dst", "staged")
        jobs = [{"id": "lockfile", "dir": "web", "argv": ["tool", "install", "--frozen"]}]
        manifest = {"id": MID, "deps": jobs, "workspace": {"mode": "dir"}, "session": {}}
        landed = {"root": self.tmp.name, "cwd": str(Path(self.tmp.name) / "web"), "created": [],
                  "ws_digest_prepared": "digest", "path_map": {}}
        with mock.patch.object(hostops.records, "_verify_bundle", return_value=(manifest, [])), \
                mock.patch.object(hostops.workspace, "land", return_value=landed), \
                mock.patch.object(hostops.workspace, "verify", return_value=[]), \
                mock.patch.object(hostops.deps, "plan") as plan, \
                mock.patch.object(hostops.deps, "run", return_value=[]) as run:
            self.assertEqual(hostops._prepare(self.ctx, MID)["state"], "prepared")
        plan.assert_not_called()
        actual = run.call_args.args[0]
        self.assertEqual([{k: v for k, v in job.items() if k != "env"} for job in actual], jobs)
        self.assertEqual(run.call_args.args[1], self.tmp.name)
        self.assertEqual(actual[0]["env"], {"AIRSHIP_MOVE_ID": MID, "AIRSHIP_MOVE_FROM": "box-a",
                                          "AIRSHIP_MOVE_TO": "box-b", "AIRSHIP_UNIT": "worker"})

    def test_source_fast_check_uses_only_the_controllers_proof(self):
        rec = self.rec("src", "quiescing")
        with mock.patch("airship.transport.call") as call:
            self.assertFalse(hostops._fast_dest(self.ctx, rec))
            rec["dest_check"] = {"to": "box-b", "ts": self.clock.time(), "checks": []}
            self.assertTrue(hostops._fast_dest(self.ctx, rec))
            self.clock.advance(60)
            self.assertFalse(hostops._fast_dest(self.ctx, rec))
            call.assert_not_called()

    def test_source_fast_check_refuses_a_failed_controller_report(self):
        rec = self.rec("src", "quiescing", dest_check={"to": "box-b", "ts": self.clock.time(),
                        "checks": [{"level": "fail", "title": "destination logged out"}]})
        with self.assertRaises(errors.AirshipError) as exc:
            hostops._fast_dest(self.ctx, rec)
        self.assertEqual(exc.exception.exit_code, 6)
        self.assertNotIn("freeze_intent_at", records.load(MID, "src"))

    def test_release_detaches_adopted_tags_without_touching_the_users_shell(self):
        from airship.model import PaneView
        self.rec("src", "committing")
        state.update("worker", role="agent", in_place=True, pane_id=self.row.pane_id,
                     pane_pid=self.row.pane_pid, server="default", socket=self.server.socket_path)
        state.lease("worker", MID, "source", "release")
        control = paths.unit_dir("worker") / "runner.json"
        store.write_json(control, {"checkpoint": "preserve"})
        handle = SimpleNamespace(set_tags=lambda tags: self.server.set_tags(self.row.pane_id, tags))
        with mock.patch.object(hostops, "_view", return_value=(self.server, PaneView(row=self.row))), \
                mock.patch.object(hostops.tmux, "AdoptedPane", return_value=handle), \
                mock.patch.object(hostops.history, "records", return_value=[]), \
                mock.patch.object(hostops.history, "archive", return_value=SimpleNamespace(id="history")), \
                mock.patch.object(hostops.workspace, "release", return_value={}):
            result = hostops.run_op(self.ctx, "release", MID, {"dest": {"id": MID, "state": "live"}})
        self.assertEqual(result["state"], "released")
        self.assertIsNotNone(self.server.pane(self.row.pane_id))
        self.assertEqual(self.server.sent, [])
        self.assertTrue(control.exists())
        self.assertIsNone(state.get("worker"))

    def test_framework_dependency_hook_can_replace_the_source_plan(self):
        from airship.framework import exec as fw_exec
        from airship.framework.model import Framework
        fw = Framework.none()
        fw.move.rehydrate = {"exec": "hook.py", "timeout_s": 3}
        self.ctx.set("fw", fw)
        rec = self.rec("dst", "staged", cwd=self.tmp.name)
        jobs = [{"id": "custom", "dir": ".", "argv": ["tool", "install"]}]
        with mock.patch.object(hostops.deps, "_repo_jobs", return_value=None), \
                mock.patch.object(fw_exec, "call", return_value={"jobs": jobs, "replace": True, "notes": ["custom deps"]}) as hook, \
                mock.patch.object(hostops.deps, "run", return_value=[]) as run:
            hostops._rehydrate(self.ctx, rec, {"deps": [{"id": "builtin", "argv": ["auto"]}]})
        self.assertEqual(hook.call_args.args[2], "move.rehydrate")
        self.assertEqual(hook.call_args.args[3]["$cwd"], self.tmp.name)
        self.assertEqual([{k: v for k, v in job.items() if k != "env"} for job in run.call_args.args[0]], jobs)
        self.assertEqual(run.call_args.args[0][0]["env"]["AIRSHIP_MOVE_ID"], MID)
        self.assertIn("custom deps", rec["notes"])

    def test_framework_dependency_failure_keeps_the_source_plan(self):
        from airship.framework import exec as fw_exec
        from airship.framework.model import Framework
        fw = Framework.none()
        fw.move.rehydrate = {"exec": "hook.py"}
        self.ctx.set("fw", fw)
        rec = self.rec("dst", "staged", cwd=self.tmp.name)
        jobs = [{"id": "builtin", "argv": ["auto"]}]
        with mock.patch.object(hostops.deps, "_repo_jobs", return_value=None), \
                mock.patch.object(fw_exec, "call", side_effect=errors.internal("hook crashed")), \
                mock.patch.object(hostops.deps, "run", return_value=[]) as run:
            hostops._rehydrate(self.ctx, rec, {"deps": jobs})
        self.assertEqual([{k: v for k, v in job.items() if k != "env"} for job in run.call_args.args[0]], jobs)
        self.assertEqual(run.call_args.args[0][0]["env"]["AIRSHIP_UNIT"], "worker")
        self.assertIn("hook crashed", rec["notes"][0])

    def test_framework_resume_note_is_rendered_for_the_moved_unit(self):
        from airship.framework.model import Framework
        note = Path(self.tmp.name) / "move-note.txt"
        note.write_text("Continue {{unit.name}} on {{host.id}}.")
        fw = Framework.none()
        fw.move.resume_note = str(note)
        self.ctx.set("fw", fw)
        rec = self.rec("dst", "verified")
        hostops._resume_note(self.ctx, rec)
        self.assertEqual(rec["report"]["resume_note"], "Continue worker on box-b.")
