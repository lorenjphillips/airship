"""Core regression cases with disposable state and in-memory panes."""
import argparse
import io
import os
import threading
from concurrent.futures import ThreadPoolExecutor
from unittest import mock

from airship import errors, paths, store, util
from airship.core import activity, adopt, decisions, delivery, history, hooks, placement
from airship.core import policy, refresh, state, status, tick, units
from airship.model import Caller, Caps, LaunchPlan
from tests.fakes import FakeClock
from tests.unit.test_inbox import InboxCase
from tests.unit.test_units import UnitFixture


class TestInputFences(InboxCase):
    def test_lifecycle_cannot_replace_an_active_delivery(self):
        claimed = delivery.claim(self.u.name)
        for fn, args in ((units.stop, (self.u.name,)), (units.restart, (self.u.name,)),
                         (units.close, (self.u.name,)), (units.rename, (self.u.name, "new"))):
            with self.subTest(command=fn.__name__):
                self.assertError("busy", fn, self.ctx, *args)
        self.assertError("busy", state.lease, self.u.name, "move", "source", "export")
        delivery.revert(self.u.name, claimed)

    def test_stale_delivery_claim_cannot_type(self):
        claimed = delivery.claim(self.u.name)
        state.update(self.u.name, delivery_claim={"token": "replacement", "at": util.now_f()})
        self.assertError("busy", delivery._emit, self.u, "text", claimed)
        delivery.revert(self.u.name, claimed)
        self.assertEqual(state.get(self.u.name)["delivery_claim"]["token"], "replacement")
        self.assertEqual(self.server.sent, [])

    def test_send_is_fenced_until_submit_check_finishes(self):
        entered, finish = threading.Event(), threading.Event()
        def submitted(*args):
            entered.set()
            self.assertTrue(finish.wait(2))
            return True
        with mock.patch.object(self.rt, "submitted", side_effect=submitted), ThreadPoolExecutor(1) as pool:
            sent = pool.submit(delivery.send, self.ctx, self.u.name, "text")
            try:
                self.assertTrue(entered.wait(2))
                self.assertError("busy", units.stop, self.ctx, self.u.name)
                self.assertEqual(state.get(self.u.name)["state"], "idle")
            finally:
                finish.set()
            self.assertEqual(sent.result(timeout=2)["result"], "sent")

    def test_submit_confirmation_waits_before_retrying_enter(self):
        started = util.monotonic()
        def submitted(*args):
            return util.monotonic() - started >= 0.3
        with mock.patch.object(self.rt, "submitted", side_effect=submitted):
            self.assertEqual(delivery.send(self.ctx, self.u.name, "text")["result"], "sent")
        self.assertGreaterEqual(util.monotonic() - started, 0.3)
        self.assertEqual(self.server.keys, [])

    def test_dialog_choice_cannot_bypass_an_input_claim(self):
        self.server.screens[self.u.pane_id] = "Do you want to proceed?\n1. Yes\n2. No"
        blocked = self.rt.blocked(delivery._view(self.u)[1], {})
        args = argparse.Namespace(target=self.u.name, choose=1, operator=True, fingerprint=blocked.fingerprint)
        claimed = delivery.claim(self.u.name)
        self.assertError("busy", delivery.cmd_dialog, self.ctx, args)
        self.assertEqual(self.server.sent, [])
        delivery.revert(self.u.name, claimed)

    def test_queue_does_not_recreate_a_deleted_unit(self):
        def gone(*args, **kw):
            state.delete(self.u.name)
            raise errors.not_ready("gone", "not_running")
        with mock.patch.object(delivery, "_emit", side_effect=gone):
            self.assertError("unit_not_found", delivery.send, self.ctx, self.u.name, "text", queue=True)
        self.assertIsNone(state.get(self.u.name))

    def test_file_stdin_and_file_errors(self):
        args = argparse.Namespace(target=self.u.name, text=None, file="-", stdin=False, queue=False)
        self.ctx.stdin = io.BytesIO(b"first\nsecond")
        delivery.cmd_send(self.ctx, args)
        self.assertEqual(self.server.sent[-1][1], "first\nsecond")
        args.file = str(paths.home() / "missing")
        self.assertError("invalid_value", delivery.cmd_send, self.ctx, args)


class TestDecisionsAndHooks(InboxCase):
    def test_forwarded_lane_keeps_its_restrictions_inside_an_inbox_unit(self):
        row = self.server.rows[self.u.pane_id]
        server = mock.Mock()
        server.show_option.return_value = self.u.name
        server.pane.return_value = row
        forwarded = '{"kind":"unit","unit":"worker","role":"lane","caps":{"oneshot":true}}'
        env = {"TMUX": "/tmp/fake,1,0", "TMUX_PANE": row.pane_id,
               "AIRSHIP_FORWARDED": "1", "AIRSHIP_CALLER": forwarded}
        with mock.patch("airship.host.tmux.ForeignServer", return_value=server), mock.patch.dict(os.environ, env):
            self.ctx.set("caller", policy.caller(self.cfg))
        self.assertError("lane_cannot_ask", policy.asker_for, self.ctx, "alias")
        self.assertError("operator_only", policy.require_operator, self.ctx, True)

    def test_inbox_dry_runs_do_not_write_or_type(self):
        d = self.ask()
        before = decisions.get(d.id).to_json()
        self.ctx.dry_run = True
        decisions.ask(self.ctx, "Plan?", "Yes", [], "", "outside")
        decisions.answer(self.ctx, d.id, accept=True, operator=True)
        delivery.send(self.ctx, self.u.name, "preview")
        refresh.request(self.ctx, self.u.name)
        self.assertEqual(decisions.get(d.id).to_json(), before)
        self.assertEqual(len(decisions.open_()), 1)
        self.assertEqual(self.server.sent, [])
        self.assertFalse(state.get(self.u.name).get("refresh"))

    def test_lane_role_is_denied_even_with_inconsistent_caps(self):
        self.ctx.set("caller", Caller(kind="unit", unit=self.u.name, role="lane", caps=Caps(inbox=True)))
        for label in (None, "alias"):
            self.assertError("lane_cannot_ask", policy.asker_for, self.ctx, label)

    def test_answer_reports_sent_queued_poll_and_verbatim_batch(self):
        first = self.answered()
        self.clock.advance(1)
        second = self.ask()
        result = decisions.answer(self.ctx, second.id, text="  Exact\ntext  ", operator=True)
        self.assertEqual(result["delivery"], "sent")
        self.assertEqual(result["decision"]["answer"], "  Exact\ntext")
        expected = "\n".join(decisions.answer_message(decisions.get(d.id)) for d in (first, second))
        self.assertEqual(self.server.sent[-1][1], expected)
        self.server.screens[self.u.pane_id] = "esc to interrupt"
        third = self.ask()
        result = decisions.answer(self.ctx, third.id, accept=True, operator=True)
        self.assertEqual(result["delivery"], "queued")
        self.assertEqual(result["reason"], "busy")
        external = self.ask(ctx=self.ctx, as_label="outside")
        result = decisions.answer(self.ctx, external.id, accept=True, operator=True)
        self.assertEqual(result["delivery"], "poll")
        self.assertFalse(result["decision"]["delivered"])

    def test_old_generation_hook_cannot_stop_resumed_session(self):
        state.update(self.u.name, launch_id="new", state="starting")
        before = state.get(self.u.name)
        with mock.patch.dict(os.environ, {"AIRSHIP_UNIT": self.u.name, "AIRSHIP_LAUNCH_ID": "old"}):
            self.assertIsNone(hooks.handle("fake", "SessionEnd", {"session_id": "sid"}))
        self.assertEqual(state.get(self.u.name), before)

    def test_turn_state_stays_current_under_a_source_lease(self):
        state.update(self.u.name, state="idle")
        state.lease(self.u.name, "mv-hooks", "source", "quiesce")
        with mock.patch.dict(os.environ, {"AIRSHIP_UNIT": self.u.name}):
            self.assertIsNone(hooks.handle("fake", "UserPromptSubmit", {"session_id": "sid", "prompt": "go"}))
            self.assertEqual(state.get(self.u.name)["state"], "working")
            self.assertIsNone(hooks.handle("fake", "Stop", {"session_id": "sid"}))
            self.assertEqual(state.get(self.u.name)["state"], "idle")
            self.assertIsNotNone(state.get(self.u.name)["idle_since"])
            hooks.handle("fake", "SessionEnd", {"session_id": "sid"})
            hooks.handle("fake", "Stop", {"session_id": "sid"})
        self.assertEqual(state.get(self.u.name)["state"], "frozen")

    def test_wrong_session_end_cannot_replace_starting_identity(self):
        state.update(self.u.name, state="starting")
        with mock.patch.dict(os.environ, {"AIRSHIP_UNIT": self.u.name}):
            hooks.handle("fake", "SessionEnd", {"session_id": "old"})
        self.assertEqual(state.get(self.u.name)["state"], "starting")
        self.assertEqual(state.get(self.u.name)["session_id"], "sid")

    def test_late_hooks_never_recreate_closed_state(self):
        state.delete(self.u.name)
        self.assertIsNone(refresh.on_stop(self.u.name, {}))
        self.assertIsNone(refresh.on_session_start(self.u.name, {}))
        self.assertIsNone(state.get(self.u.name))

    def test_session_start_clears_manual_request_and_old_dialog(self):
        state.update(self.u.name, refresh=True, blocked={"fingerprint": "old"}, notify_type="permission")
        refresh.on_session_start(self.u.name, {"source": "resume", "session_id": "sid"})
        st = state.get(self.u.name)
        self.assertFalse(st["refresh"])
        self.assertIsNone(st["blocked"])
        self.assertEqual(st["notify_type"], "")


class TestClearWatcherFences(InboxCase):
    def test_old_watcher_cannot_clear_restarted_unit(self):
        state.update(self.u.name, phase="clearing", handoff_at=util.now())
        def changed(name):
            state.update(name, started=util.now(), phase="", refresh=False)
            return ""
        with mock.patch.object(refresh, "busy", side_effect=changed):
            result = refresh.clear_watch(self.u.name)
        self.assertEqual(result["result"], "skipped")
        self.assertEqual(self.server.sent, [])
        self.assertFalse(state.get(self.u.name).get("cooldown_until"))

    def test_deleted_unit_is_not_resurrected_by_watcher(self):
        state.update(self.u.name, phase="clearing")
        def gone(name):
            state.delete(name)
            return "transaction"
        with mock.patch.object(refresh, "busy", side_effect=gone):
            self.assertEqual(refresh.clear_watch(self.u.name)["result"], "skipped")
        self.assertIsNone(state.get(self.u.name))

    def test_resume_from_old_cycle_is_never_queued(self):
        state.update(self.u.name, phase="handoff", handoff_at=123)
        expected = {"phase": "", "handoff_at": 122}
        self.assertError("refreshing", delivery._send, self.ctx, self.u.name, "old resume", True, expected=expected)
        self.assertFalse(state.get(self.u.name).get("outbox"))


class TestLifecycleAndReadModel(UnitFixture):
    def test_reused_managed_pane_is_not_sent_to_restarted_or_killed(self):
        u = self.launch()
        row = self.server.rows[u.pane_id]
        row.pane_pid += 100
        row.tags.clear()
        loaded = units.find(u.name)
        self.assertEqual(loaded.pane_pid, u.pane_pid)
        self.assertEqual(units._snapshot(u.name)[2].activity, "stopped")
        self.assertCode("not_running", delivery._view, loaded)
        self.assertCode("not_managed", units.restart, self.ctx, u.name)
        units.close(self.ctx, u.name)
        self.assertIsNotNone(self.server.pane(u.pane_id))

    def test_exec_rechecks_move_lease_before_spawning_runtime(self):
        from airship.core import oneshot
        u = self.launch(role="lane", kind="runner", run="/tmp/fake-runner.py")
        self.ctx.set("caller", Caller(kind="unit", unit=u.name))
        def plan(*args):
            state.lease(u.name, "move", "source", "export")
            return LaunchPlan(["fake-agent"])
        with mock.patch.object(self.rt, "launch", side_effect=plan), \
             mock.patch("airship.core.oneshot.subprocess.Popen") as spawn:
            self.assertCode("unit_moving", oneshot.run, self.ctx, {"key": "step", "prompt": "Work"})
        spawn.assert_not_called()

    def test_exec_spawn_failure_raises_airship_error(self):
        from airship.core import oneshot
        u = self.launch(role="lane", kind="runner", run="/tmp/fake-runner.py")
        self.ctx.set("caller", Caller(kind="unit", unit=u.name))
        with mock.patch("airship.core.oneshot.subprocess.Popen", side_effect=FileNotFoundError("missing")):
            self.assertCode("internal", oneshot.run, self.ctx, {"key": "step", "prompt": "Work"})
        self.assertIsNone(store.read_json(paths.unit_dir(u.name) / "exec.json")["step"]["finished"])

    def test_adoption_rechecks_runtime_identity_before_killing(self):
        row = self.foreign_pane()
        original = adopt._source
        count = 0
        def source(*args):
            nonlocal count
            result = list(original(*args))
            count += 1
            if count > 1:
                result[4] = {**result[4], "pid": result[4]["pid"] + 1}
            return tuple(result)
        with mock.patch.object(adopt, "_source", side_effect=source), \
             mock.patch("airship.host.procs.kill_pids") as kill:
            self.assertCode("not_adoptable", adopt.adopt, self.ctx, "default:" + row.pane_id,
                            name="managed", mode="reparent")
        kill.assert_not_called()
        self.assertIsNone(state.get("managed"))
        self.assertFalse(row.unit)

    def test_fast_tick_observes_dialogs_on_hook_runtime_adopted_in_place(self):
        row = self.foreign_pane()
        u = adopt.adopt(self.ctx, "default:" + row.pane_id)
        self.foreign.screens[row.pane_id] = "Do you want to proceed?\n1. Yes\n2. No"
        tick.tick(self.ctx, fast=True)
        self.assertEqual(state.get(u.name)["blocked"]["options"], ["Yes", "No"])
        self.assertEqual(store.read_jsonl(paths.events_file())[-1]["type"], "blocked")

    def test_status_discovery_cannot_recreate_closed_state(self):
        u = self.launch()
        original = status.unit_activity
        def closed(*args):
            act, obs = original(*args)
            state.delete(u.name)
            obs.session_id = "discovered"
            return act, obs
        with mock.patch.object(status, "unit_activity", side_effect=closed):
            status.host_status(self.ctx)
        self.assertIsNone(state.get(u.name))

    def test_stale_status_cannot_clear_a_new_hook_notification(self):
        from airship.core import notify
        u = self.launch()
        original = status.unit_activity
        def observed(*args):
            result = original(*args)
            state.update(u.name, blocked={"fingerprint": "new"}, state="waiting")
            notify.emit("blocked", "Needs input", "Permission", unit=u.name, fingerprint="new")
            return result
        with mock.patch.object(status, "unit_activity", side_effect=observed):
            status.host_status(self.ctx)
        self.assertIsNone(notify.emit("blocked", "Needs input", "Permission", unit=u.name, fingerprint="new"))
        self.assertEqual(len(store.read_jsonl(paths.events_file())), 1)

    def test_status_collection_does_not_recreate_units_closed_by_hook(self):
        u = self.launch()
        self.ctx.fw.status.exec = "status.py"
        def collected(*args, **kw):
            state.delete(u.name)
            return {"units": {u.name: {"chips": [], "data": {}}}}
        with mock.patch("airship.framework.exec.call", side_effect=collected):
            tick._status_collect(self.ctx, [u], [], {})
        self.assertIsNone(state.get(u.name))

    def test_missing_prompt_file_is_an_airship_error_before_launch(self):
        self.assertCode("invalid_value", self.launch, prompt_file=str(paths.home() / "missing"))
        self.assertEqual(state.names(), [])

    def test_tick_restart_rechecks_snapshot_after_cli_restart(self):
        u = self.launch(role="orchestrator")
        self.ctx._airship_restart_expected = {k: state.get(u.name).get(k) for k in ("name", "launch_id", "started", "pane_pid")}
        state.update(u.name, launch_id="replacement")
        self.server.calls.clear()
        self.assertCode("busy", units.restart, self.ctx, u.name)
        self.assertFalse(any(verb == "respawn-pane" for verb, _ in self.server.calls))

    def test_real_tick_restarts_preserve_budget_until_manual_restart(self):
        clock = FakeClock(10000)
        old = util.set_clock(clock)
        self.addCleanup(util.set_clock, old)
        self.cfg.raw["tick"] = {"restart_after_minutes": 0, "max_restarts": 1}
        u = self.launch(role="orchestrator")
        self.server.rows[u.pane_id].pane_dead = True
        self.assertEqual(tick.tick(self.ctx)[0]["result"], "waiting")
        clock.advance(3)
        self.assertEqual(tick.tick(self.ctx)[0]["result"], "restarted")
        self.server.rows[u.pane_id].pane_dead = True
        clock.advance(3)
        self.assertEqual(tick.tick(self.ctx)[0]["result"], "giveup")
        self.assertEqual(len(state.get(u.name)["restart_times"]), 1)
        self.ctx.command = "restart"
        units.restart(self.ctx, u.name)
        self.assertEqual(state.get(u.name)["restart_times"], [])
        self.assertFalse(state.get(u.name)["restart_giveup"])

    def test_restart_message_uses_ready_gate_after_resume(self):
        u = self.launch()
        message = "Continue\nwithout reformatting"
        units.restart(self.ctx, u.name, message=message)
        self.assertIsNone(self.rt.launched[-1].prompt)
        self.assertEqual(self.rt.launched[-1].resume_id, u.session_id)
        self.assertEqual(self.server.sent[-1], (u.pane_id, message))

    def test_restart_tightens_stored_permission_and_rotates_generation(self):
        self.host.permissions = {"mode": "unattended"}
        u = self.launch(permission="auto")
        before = state.get(u.name)["launch_id"]
        self.host.permissions = {"mode": "ask"}
        units.restart(self.ctx, u.name)
        self.assertEqual(self.rt.launched[-1].permission, "ask")
        self.assertNotEqual(state.get(u.name)["launch_id"], before)

    def test_stale_sweep_handle_cannot_kill_restarted_unit(self):
        u = self.launch(role="lane")
        state.update(u.name, started=u.started + 1)
        self.server.calls.clear()
        self.assertCode("busy", history.close, u)
        self.assertTrue(self.server.has_session(u.name))
        self.assertFalse(any(verb.startswith("kill") for verb, _ in self.server.calls))

    def test_capacity_and_dry_tick_do_not_archive_gone_adoptees(self):
        row = self.foreign_pane()
        u = adopt.adopt(self.ctx, "default:" + row.pane_id)
        row.pane_pid += 100
        before = state.get(u.name)
        placement.capacity(self.ctx, self.ctx.host_id)
        tick.tick(self.ctx, dry=True)
        self.assertEqual(state.get(u.name), before)
        self.assertEqual(history.records(), [])

    def test_repeated_reads_of_gone_adoptees_are_idempotent(self):
        clock = FakeClock(10000)
        old = util.set_clock(clock)
        self.addCleanup(util.set_clock, old)
        row = self.foreign_pane()
        u = adopt.adopt(self.ctx, "default:" + row.pane_id)
        row.pane_pid += 100
        units.list_units()
        before = state.get(u.name)
        clock.advance(10)
        units.list_units()
        self.assertEqual(state.get(u.name), before)
        self.assertEqual(len(history.records()), 1)

    def test_status_decision_liveness_age_and_notification_payload(self):
        clock = FakeClock(10000)
        old = util.set_clock(clock)
        self.addCleanup(util.set_clock, old)
        u = self.launch()
        self.ctx.set("caller", Caller(kind="unit", unit=u.name, caps=Caps(inbox=True)))
        d = decisions.ask(self.ctx, "Proceed?", "Yes", [], "", None)
        clock.advance(30)
        self.server.screens[u.pane_id] = "Do you want to proceed?\n1. Yes\n2. No"
        result = status.host_status(self.ctx)
        self.assertEqual(result["decisions"][0]["age_s"], 30)
        self.assertTrue(result["decisions"][0]["asker_live"])
        event = result["events"][-1]
        self.assertEqual(event["data"]["options"], ["Yes", "No"])
        self.assertEqual(event["data"]["kind"], "permission")
        state.delete(u.name)
        self.server.rows.clear()
        self.assertFalse(decisions._public(decisions.get(d.id))["asker_live"])

    def test_other_target_matches_tmux_target(self):
        row = self.foreign_pane()
        result = status.host_status(self.ctx)
        self.assertEqual(result["other"][0]["target"], row.target)

    def test_watch_emits_frames_beats_and_errors_per_host(self):
        events = []
        self.ctx.emit = events.append
        row = {"id": "local", "reachable": True, "ts": 1}
        changed_time = {**row, "ts": 2}
        failed = {**row, "reachable": False, "error": errors.unreachable("offline").to_json()}
        frames = [{"hosts": [r]} for r in (row, changed_time, failed, row)]
        with mock.patch.object(status, "status", side_effect=frames), \
             mock.patch.object(util, "sleep", side_effect=[None, None, None, KeyboardInterrupt]):
            with self.assertRaises(KeyboardInterrupt):
                status.watch(self.ctx, ["local"], 2)
        self.assertEqual([e["type"] for e in events], ["host", "host_beat", "host_error", "host"])

    def test_watch_refresh_forces_frame_and_eof_keeps_polling(self):
        self.ctx.stdin = io.BytesIO(b"refresh\n")
        events = []
        self.ctx.emit = events.append
        row = {"id": "local", "reachable": True}
        with mock.patch.object(status, "status", return_value={"hosts": [row]}), \
             mock.patch("airship.core.status.select.select", return_value=([self.ctx.stdin], [], [])), \
             mock.patch.object(util, "sleep", side_effect=KeyboardInterrupt):
            with self.assertRaises(KeyboardInterrupt):
                status.watch(self.ctx, ["local"], 2)
        self.assertEqual([e["type"] for e in events], ["host", "host"])

    def test_remote_watch_keeps_one_stream_and_preserves_caller_context(self):
        from airship import transport
        entered, finish = threading.Event(), threading.Event()
        row = {"id": "peer", "reachable": True}
        events = []
        self.ctx.emit = events.append
        identity = '{"kind":"unit","unit":"worker"}'
        def stream(cfg, host, argv, *, on_event, input, cancel):
            self.assertEqual(host, "peer")
            self.assertEqual(transport._caller.get(), identity)
            on_event({"event": {"type": "host", "data": row}})
            entered.set()
            self.assertTrue(finish.wait(2))
            for _ in range(100):
                on_event({"event": {"type": "host_beat", "host": host}})
                threading.Event().wait(0.01)
            self.fail("closed watch callback must cancel the stream")
        token = transport._caller.set(identity)
        self.addCleanup(transport._caller.reset, token)
        def loop(ctx, local, interval, updates, remote, controls):
            self.assertEqual(local, [])
            self.assertTrue(entered.wait(2))
            self.assertEqual(updates.get(timeout=2), ("peer", row))
            finish.set()
            raise KeyboardInterrupt
        with mock.patch("airship.inventory.is_local", return_value=False), \
             mock.patch.object(transport, "stream", side_effect=stream) as followed, \
             mock.patch.object(transport, "call") as called, \
             mock.patch.object(status, "_watch_loop", side_effect=loop):
            with self.assertRaises(KeyboardInterrupt):
                status.watch(self.ctx, ["peer"], 2)
        self.assertEqual(followed.call_count, 1)
        called.assert_not_called()
