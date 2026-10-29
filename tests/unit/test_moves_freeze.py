"""Live freeze regressions on disposable sockets and synthetic runtime files."""
import argparse
import contextlib
import os
from pathlib import Path
import shlex
import shutil
import sys
import unittest
from unittest import mock

from airship import errors, paths, store
from airship.core import state
from airship.host import procs
from airship.model import Activity, Caps, Observation, PaneView, Unit
from airship.moves import api, checks, driver, facts, hostops, records, workspace
from airship.runtimes.base import SessionRef, ToolCheck, _detect
from airship.runtimes.claude.adapter import Claude
from airship.runtimes.stub.adapter import Stub
from tests.fakes import FakeRuntime
from tests.unit import test_host_tmux as tmux_fixture, test_moves_hostops as host_fixture

MID = host_fixture.MID
_abort_workspace = workspace.abort
_source_facts = facts.source_facts
_run_source = checks.run_source


@unittest.skipUnless(shutil.which("tmux"), "tmux is required")
class TestLiveFreeze(unittest.TestCase):
    setUp = tmux_fixture.RealTmux.setUp
    new_server = tmux_fixture.RealTmux.new_server
    kill_servers = tmux_fixture.RealTmux.kill_servers
    wait = tmux_fixture.RealTmux.wait

    def fixture(self, runtime="claude"):
        from airship.config import Config
        from airship.context import Ctx
        self.stack = self.enterContext(contextlib.ExitStack())
        self.stack.enter_context(mock.patch.dict(os.environ, HOME=str(self.root / "user")))
        Path.home().mkdir()
        workspace = self.root / "workspace"
        workspace.mkdir()
        script = self.root / (runtime + ".py")
        script.write_text("import os,time,pathlib\n"
                          "pathlib.Path('ready').write_text(str(os.getpid()))\n"
                          "print('idle',flush=True)\ntime.sleep(60)\n")
        # Keep the enclosing shell alive after its child exits.
        argv = ([sys.executable, "-m", "airship.runtimes.stub.tui", "--session-id", "same-session"]
                if runtime == "stub" else [sys.executable, str(script)])
        command = shlex.join(argv) + "; read answer"
        row = self.s.new_session("worker", ["/bin/sh", "-c", command], cwd=str(workspace),
                                 env={"AIRSHIP_UNIT": "worker", "PYTHONPATH": str(Path(__file__).resolve().parents[2])})
        detector = Stub().detect if runtime == "stub" else lambda args: _detect(runtime, args)
        self.wait((paths.unit_dir("worker") / "stub-state.json").exists if runtime == "stub" else (workspace / "ready").exists)
        pid = self.wait(lambda: next((p["pid"] for p in procs.proc_tree(row.pane_pid, procs.proc_table())
                                     if detector(p["args"])), None))
        u = Unit("worker", "box-a", runtime=runtime, origin="adopted", in_place=True,
                 caps=Caps(), pane_id=row.pane_id, pane_pid=row.pane_pid,
                 socket=self.s.socket_path, server=self.s.name, dir=str(workspace), session_id="same-session")
        spec = {**u.to_json(), "cwd": u.dir, "pane_pid": None}
        ctx = Ctx(cfg=Config(), host_id="box-a")
        rt = FakeRuntime()
        rt.detect = detector
        rt.observe = lambda *args: Observation(activity="idle", turn_active=False)
        rt.session_ref = lambda *args: SessionRef("same-session", [])
        rt.session_quiescent = lambda ref: "session is live" if procs.pid_alive(pid) else ""
        if runtime == "claude":
            from airship.runtimes.claude import session
            store.write_json(session._root() / "sessions" / f"{pid}.json", {"sessionId": "same-session", "pid": pid})
            adapter = Claude()
            self.stack.enter_context(mock.patch.object(adapter, "probe", return_value={}))
            rt.session_quiescent = adapter.session_quiescent
        state.update("worker", **{k: v for k, v in u.to_json().items() if k != "name"})
        state.lease("worker", MID, "source", "quiesce")
        rec = records._new(MID, "src", "quiescing", name="worker", unit="worker", source="box-a", to="box-b",
                           spec=spec, when="idle", state_snapshot=state.get("worker"))
        records.save(MID, "src", rec)
        for target, value in (("units.find", u), ("tmux.watched", [self.s]), ("_runtime", rt),
                              ("facts.source_facts", {}), ("checks.run_source", []), ("_fast_dest", True)):
            parts = target.split(".")
            owner = hostops if len(parts) == 1 else getattr(hostops, parts[0])
            self.stack.enter_context(mock.patch.object(owner, parts[-1], return_value=value))
        self.stack.enter_context(mock.patch("airship.runtimes.get", return_value=rt))
        self.stack.enter_context(mock.patch.object(hostops.freeze, "strays", return_value=[]))
        return ctx, rt, u, pid

    def assert_idle_stops(self, runtime):
        ctx, rt, u, pid = self.fixture(runtime)
        def snapshot(*args):
            self.assertFalse(procs.pid_alive(pid))
            self.assertEqual(rt.session_quiescent(SessionRef("same-session", [])), "")
            return {"workspace": {"mode": "none"}}
        with mock.patch.object(hostops.workspace, "snapshot", side_effect=snapshot):
            result = hostops._export(ctx, MID)
        self.assertEqual(result["state"], "snapshotted")
        self.assertTrue(result["source_stopped_at"])
        self.assertFalse(self.s.pane(u.pane_id).pane_dead)

    def test_idle_adopted_claude_stops_before_snapshot(self):
        self.assert_idle_stops("claude")

    def test_idle_adopted_stub_stops_before_snapshot(self):
        self.assert_idle_stops("stub")

    def test_unidentifiable_runtime_is_untouched(self):
        ctx, rt, u, pid = self.fixture()
        rt.detect = lambda args: False
        with mock.patch.object(hostops.freeze, "kill_and_confirm") as kill, \
                mock.patch.object(hostops.workspace, "snapshot") as snapshot:
            with self.assertRaises(errors.AirshipError) as exc:
                hostops._job(ctx, "export", MID)
        self.assertEqual(exc.exception.code, "preflight_failed")
        self.assertIn("worker", exc.exception.message)
        self.assertIn("untouched and still running", exc.exception.message)
        self.assertTrue(exc.exception.hint)
        self.assertTrue(procs.pid_alive(pid))
        self.assertNotIn("freeze_intent_at", records.load(MID, "src"))
        kill.assert_not_called()
        snapshot.assert_not_called()

    def test_stop_refusal_preserves_the_original_live_source(self):
        ctx, rt, u, pid = self.fixture()
        with mock.patch.object(hostops.freeze, "kill_and_confirm", side_effect=lambda pids: pids), \
                mock.patch.object(hostops.workspace, "snapshot") as snapshot:
            with self.assertRaises(errors.AirshipError) as exc:
                hostops._job(ctx, "export", MID)
        self.assertEqual(exc.exception.code, "preflight_failed")
        self.assertIn("worker", exc.exception.message)
        self.assertIn("untouched and still running", exc.exception.message)
        self.assertTrue(exc.exception.hint)
        with mock.patch.object(hostops, "_start") as start:
            result = hostops.run_op(ctx, "rollback", MID, {})
        self.assertEqual(result["state"], "cancelled")
        self.assertTrue(procs.pid_alive(pid))
        self.assertFalse(self.s.pane(u.pane_id).pane_dead)
        snapshot.assert_not_called()
        start.assert_not_called()

    def test_move_check_adopted_safety_uses_live_process_tree(self):
        from types import SimpleNamespace
        ctx, rt, u, pid = self.fixture()
        state.release_lease(u.name)
        table = procs.proc_table()
        row = self.s.pane(u.pane_id)
        ctx._airship_poll = SimpleNamespace(procs=table, rows=lambda: [row],
            view=lambda r: PaneView(row=r, procs=table, capture=self.s.capture))
        # The production facts collector must feed the adopted safety check.
        with mock.patch.object(facts, "unit_activity", return_value=(Activity("idle"), Observation())), \
                mock.patch.object(facts.freeze, "containers", return_value=[]), \
                mock.patch.object(facts.freeze, "ports", return_value=[]), \
                mock.patch.object(facts.freeze, "_shared_stack", return_value=[]):
            for identifiable, transcript in ((True, True), (False, True), (True, False)):
                rt.detect = lambda args, found=identifiable: found and _detect("claude", args)
                rt.session_ref = lambda *args: SessionRef("same-session", ["fixture"] if transcript else [])
                rt.carry_strategy = lambda ref, dest: ("resume" if ref.files else "handoff", "fixture")
                result = _source_facts(ctx, u.name, {})
                check = next(c for c in _run_source(result, {}) if c.id == "unit.adopted")
                self.assertEqual(check.level, "info" if identifiable and transcript else "fail")
                self.assertTrue(procs.pid_alive(pid))

    def test_move_view_cannot_select_another_live_claude_session(self):
        from airship.runtimes.claude import session
        ctx, rt, u, pid = self.fixture()
        foreign = {"pid": os.getpid(), "ppid": 1, "uid": os.getuid(), "pgid": os.getpid(), "args": "claude"}
        store.write_json(session._root() / "sessions" / f"{foreign['pid']}.json",
                         {"sessionId": "other-session", "pid": foreign["pid"]})
        table = [foreign, *procs.proc_table()]
        adapter = Claude()
        with mock.patch.object(hostops.procs, "proc_table", return_value=table), \
                mock.patch.object(adapter, "check", return_value=ToolCheck(True, None, "1")):
            _, pv = hostops._view(u)
            ref = adapter.session_ref(u, pv)
        self.assertEqual(ref.id, "same-session")
        self.assertNotIn(foreign, pv.procs)
        self.assertTrue(procs.pid_alive(foreign["pid"]))


class TestPartialFreeze(unittest.TestCase):
    setUp = host_fixture.TestHostOps.setUp
    rec = host_fixture.TestHostOps.rec

    def test_failures_after_reserve_abort_and_restore_source(self):
        for phase in ("preflight", "freeze", "snapshot"):
            with self.subTest(phase=phase):
                failure = errors.refused("worker: injected " + phase + " failure", "preflight_failed",
                                         hint="fix the fixture and retry")
                dest = str(Path(self.tmp.name) / "destination")
                with mock.patch.dict(os.environ, AIRSHIP_HOME=dest), \
                        mock.patch.object(hostops.placement, "reserve", return_value={"id": MID}):
                    hostops._reserve(self.ctx, MID, {"source": "box-a", "spec": self.spec})
                self.rec("src", "quiescing")
                self.server.kill_session("worker")
                self.row = self.server.new_session("worker", ["fake-agent"], cwd=self.tmp.name)
                self.server.screens[self.row.pane_id] = "> "
                self.u.pane_id, self.u.pane_pid = self.row.pane_id, self.row.pane_pid
                state.update("worker", pane_id=self.row.pane_id, runtime="fake", session_id="same-session")
                state.lease("worker", MID, "source", "quiesce")
                def kill(pids):
                    self.row.pane_dead = True
                    return []
                with mock.patch.object(hostops.facts, "source_facts", side_effect=failure if phase == "preflight" else None,
                                       return_value={}), \
                        mock.patch.object(hostops.checks, "run_source", return_value=[]), \
                        mock.patch.object(hostops, "_fast_dest", return_value=True), \
                        mock.patch.object(hostops.freeze, "classify", return_value={"agent": [42]}), \
                        mock.patch.object(hostops.freeze, "kill_and_confirm", side_effect=kill), \
                        mock.patch.object(self.rt, "session_quiescent", return_value="injected freeze failure" if phase == "freeze" else ""), \
                        mock.patch.object(hostops.workspace, "snapshot", side_effect=failure):
                    with self.assertRaises(errors.AirshipError) as exc:
                        hostops._job(self.ctx, "export", MID)
                self.assertEqual(exc.exception.code, "preflight_failed")
                with mock.patch.dict(os.environ, AIRSHIP_HOME=dest), \
                        mock.patch.object(hostops.workspace, "abort", side_effect=_abort_workspace):
                    aborted = hostops.run_op(self.ctx, "abort", MID, {})
                    self.assertTrue(aborted["abort_complete"])
                    self.assertEqual(aborted["created"], [])
                def restart(*args, **kw):
                    self.row = self.server.new_session("worker", ["fake-agent"], cwd=self.tmp.name)
                    self.u.pane_id, self.u.pane_pid = self.row.pane_id, self.row.pane_pid
                    state.update("worker", pane_id=self.row.pane_id)
                    return self.u
                with mock.patch.object(hostops, "_start", side_effect=restart) as start:
                    rolled = hostops.run_op(self.ctx, "rollback", MID, {})
                self.assertEqual(rolled["state"], "cancelled" if phase == "preflight" else "rolled_back")
                self.assertEqual(start.call_count, 0 if phase == "preflight" else 1)
                self.assertEqual(api.unit_move_fields("worker")["move"]["error"]["code"], "preflight_failed")
                with mock.patch.dict(os.environ, AIRSHIP_HOME=dest):
                    paths.move_file(MID, ".dst.json").unlink()

    def test_frozen_record_without_stop_timestamp_never_snapshots_or_raises_internal(self):
        self.rec("src", "frozen", freeze_intent_at=self.clock.time(), session_ref={"id": "same-session"})
        with mock.patch.object(self.rt, "session_quiescent", return_value="session is live"), \
                mock.patch.object(hostops.workspace, "snapshot") as snapshot:
            with self.assertRaises(errors.AirshipError) as exc:
                hostops._job(self.ctx, "export", MID)
        self.assertEqual(exc.exception.code, "preflight_failed")
        snapshot.assert_not_called()
        with mock.patch.object(hostops, "_start", return_value=self.u) as start:
            result = hostops.run_op(self.ctx, "rollback", MID, {})
        self.assertEqual(result["state"], "rolled_back")
        start.assert_called_once()
        row = driver.cmd_move_ls(self.ctx, argparse.Namespace())["moves"][0]
        self.assertEqual(row["error"]["code"], "preflight_failed")
        self.assertIn("session is live", api.unit_move_fields("worker")["move"]["error"]["message"])

    def test_retry_of_failed_session_quiescence_rechecks_before_snapshot(self):
        self.rec("src", "frozen", source_stopped_at=self.clock.time(), session_ref={"id": "same-session"})
        with mock.patch.object(self.rt, "session_quiescent", return_value="session is live"), \
                mock.patch.object(hostops.workspace, "snapshot") as snapshot:
            with self.assertRaises(errors.AirshipError) as exc:
                hostops._job(self.ctx, "export", MID)
        self.assertEqual(exc.exception.code, "preflight_failed")
        snapshot.assert_not_called()

    def test_early_rollback_keeps_error_and_live_source_visible(self):
        self.rec("src", "quiescing")
        state.update("worker", pane_id=self.row.pane_id, outbox=[{"text": "pending"}])
        failure = errors.refused("worker: source unit is untouched and still running", "preflight_failed",
                                 hint="reparent the unit, then retry")
        with mock.patch.object(hostops, "_start") as start:
            hostops.run_op(self.ctx, "rollback", MID, {"error": failure.to_json(), "failed_phase": "freeze"})
        start.assert_not_called()
        self.assertIsNotNone(self.server.pane(self.row.pane_id))
        self.assertEqual(state.get("worker")["outbox"], [{"text": "pending"}])
        self.assertEqual(api.unit_move_fields("worker")["move"]["error"]["code"], "preflight_failed")

    def test_rollback_outcome_and_text_ls_show_original_failure(self):
        from airship.cli import text
        failure = errors.refused("session is live", "preflight_failed", hint="stop the other session driver")
        rec = self.rec("src", "rolled_back", error=failure.to_json(), failed_phase="freeze")
        cache = {"id": MID, "unit": "worker", "src": "box-a", "dst": "box-b"}
        outcome = driver._outcome(cache, "rolled_back", rec)
        self.assertIn("session is live", outcome.message)
        self.assertIn(failure.hint, outcome.hint)
        rendered = text._units({"units": [{"name": "worker", "activity": "idle", "move": api._row(MID)}]})
        self.assertIn("move failed", rendered)
        self.assertIn("session is live", rendered)
        self.assertNotIn("moving →", rendered)

    def test_adopted_preflight_rejects_unsafe_stop_but_allows_safe_resume_without_caps(self):
        for safe in (False, True):
            with self.subTest(safe=safe):
                report = {"unit": {"exists": True, "alive": True, "adopted": True,
                                    "name": "worker", "caps": Caps().to_json(), "move_safe": safe,
                                    "move_remedy": "reparent the unit, then retry"}}
                row = next(c for c in checks.run_source(report, {}) if c.id == "unit.adopted")
                self.assertEqual(row.level, "info" if safe else "fail")
                if not safe:
                    self.assertIn("worker", row.detail)
                    self.assertTrue(row.remedy)
