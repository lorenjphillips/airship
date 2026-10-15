"""Recovery TTLs, retention safety and optional status fields on temporary homes."""
import os
from pathlib import Path
import tempfile
import unittest
from unittest import mock

from airship import errors, paths, store
from airship.config import Config
from airship.context import Ctx
from airship.core import state
from airship.moves import api, gc, hostops, records
from tests.fakes import FakeClock

MID = "mv-20300101T000000-worker-a1b2"


class TestGCAPI(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.env = mock.patch.dict(os.environ, AIRSHIP_HOME=self.tmp.name)
        self.env.start()
        self.addCleanup(self.env.stop)
        self.clock_cm = FakeClock().installed()
        self.clock = self.clock_cm.__enter__()
        self.addCleanup(self.clock_cm.__exit__, None, None, None)
        self.ctx = Ctx(cfg=Config(raw={"self": "box-a", "moves": {"self_heal_min": 1, "retain_days": 1}}), host_id="box-a")

    def rec(self, side, phase, **kw):
        rec = records._new(MID, side, phase, name="worker", unit="worker", source="box-a", to="box-b", spec={"name": "worker"}, **kw)
        records.save(MID, side, rec)
        return rec

    def test_self_heal_pre_fence_only(self):
        for phase in ("frozen", "snapshotted"):
            self.rec("src", phase, driver={"beat": self.clock.time() - 61})
            with mock.patch.object(hostops, "run_op", return_value={}) as op, mock.patch.object(gc.notify, "emit"):
                self.assertEqual(gc.self_heal(self.ctx), [MID])
                op.assert_called_once_with(self.ctx, "rollback", MID, {})
        self.rec("src", "committing", driver={"beat": self.clock.time() - 61})
        with mock.patch.object(hostops, "run_op") as op, mock.patch("airship.moves.driver._spawn") as spawn, \
                mock.patch.object(gc.notify, "emit"):
            self.assertEqual(gc.self_heal(self.ctx), [])
            op.assert_not_called()
            spawn.assert_called_once()
            self.assertTrue(spawn.call_args.args[1]["take_over"])

    def test_fresh_lease_prevents_self_heal(self):
        self.rec("src", "frozen", driver={"beat": self.clock.time()})
        with mock.patch.object(hostops, "run_op") as op:
            self.assertEqual(gc.self_heal(self.ctx), [])
            op.assert_not_called()

    def test_expiry_never_touches_started_destination(self):
        for phase in records.DST_STATES:
            self.rec("dst", phase, expires_at=self.clock.time() - 1)
            with mock.patch.object(hostops, "run_op", return_value={}) as op:
                expected = [MID] if phase in ("reserved", "staged", "prepared") else []
                self.assertEqual(gc.expire_reservations(self.ctx), expected)
                self.assertEqual(op.call_count, bool(expected))

    def test_active_job_prevents_expiry(self):
        self.rec("dst", "prepared", expires_at=self.clock.time() - 1)
        with mock.patch.object(records, "_job_running", return_value=True):
            self.assertEqual(gc.expire_reservations(self.ctx), [])

    def test_auto_resume_and_disabled_mode(self):
        self.rec("drive", "active", src="box-a", dst="box-b", pid=42)
        with mock.patch.object(gc.procs, "pid_alive", return_value=False), mock.patch("airship.moves.driver._spawn") as spawn:
            self.assertEqual(gc.auto_resume(self.ctx), [MID])
            spawn.assert_called_once()
        self.ctx.cfg.raw["moves"]["auto_resume"] = False
        self.assertEqual(gc.auto_resume(self.ctx), [])

    def test_completed_driver_is_not_restarted(self):
        self.rec("drive", "done", src="box-a", dst="box-b", done=self.clock.time(), result={"outcome": "moved"})
        with mock.patch("airship.moves.driver._spawn") as spawn:
            self.assertEqual(gc.auto_resume(self.ctx), [])
            spawn.assert_not_called()

    def test_interrupted_outcome_is_restarted(self):
        self.rec("drive", "attention", src="box-a", dst="box-b", done=self.clock.time(), error={"kind": "release_pending"})
        with mock.patch("airship.moves.driver._spawn") as spawn:
            self.assertEqual(gc.auto_resume(self.ctx), [MID])
            spawn.assert_called_once()

    def test_retention_keeps_active_and_recent(self):
        self.rec("src", "committing")
        self.clock.advance(86401)
        self.assertEqual(gc.retention(self.ctx), [])
        self.rec("src", "released")
        self.assertEqual(gc.retention(self.ctx), [])

    def test_retention_removes_terminal_artifacts_but_not_locks(self):
        self.rec("src", "released")
        retained = paths.moves_dir() / "retained" / MID
        retained.mkdir(parents=True)
        (retained / "bundle").write_text("backup")
        self.clock.advance(86401)
        self.assertEqual(gc.retention(self.ctx), [MID])
        self.assertFalse(retained.exists())
        self.assertIsNone(records.load(MID, "src"))
        self.assertTrue(paths.move_file(MID, ".lock").exists())

    def test_status_optional_fields_and_rollback_visibility(self):
        self.assertEqual(api.unit_move_fields("worker"), {})
        state.update("worker", moved_from="box-a", moved_at=self.clock.time(), move_notes=["note"])
        self.assertEqual(api.unit_move_fields("worker")["move_notes"], ["note"])
        self.rec("src", "rolled_back")
        state.update("worker", move_failed=MID, move_failed_at=self.clock.time())
        self.assertEqual(api.unit_move_fields("worker")["move"]["state"], "rolled_back")
        self.assertEqual(len(api.host_moves(self.ctx)), 1)
        self.clock.advance(601)
        self.assertNotIn("move", api.unit_move_fields("worker"))
        self.assertEqual(api.host_moves(self.ctx), [])

    def test_persistent_attention(self):
        self.rec("src", "committing")
        self.rec("drive", "failed", error={"kind": "frozen", "hint": "resume"})
        self.clock.advance(86400)
        self.assertEqual(api.host_moves(self.ctx)[0]["state"], "frozen")

    def test_tick_continues_after_failure(self):
        with mock.patch.object(gc, "auto_resume", side_effect=errors.internal("failed")), \
                mock.patch.object(gc, "self_heal", return_value=[MID]), \
                mock.patch.object(gc, "expire_reservations", return_value=[]), mock.patch.object(gc, "retention", return_value=[]):
            # Mock functions need stable duty labels just like the real functions.
            gc.auto_resume.__name__ = "auto_resume"
            gc.self_heal.__name__ = "self_heal"
            gc.expire_reservations.__name__ = "expire_reservations"
            gc.retention.__name__ = "retention"
            result = api.on_tick(self.ctx)
        self.assertEqual(result[0]["action"], "auto_resume")
        self.assertEqual(result[1], {"move_id": MID, "action": "self_heal"})

    def test_forced_rollback_returning_destination_files_one_decision(self):
        from airship.moves import driver
        src = self.rec("src", "rolled_back", forced_dest_down="box-b")
        cache = {"id": MID, "src": "box-a", "dst": "box-b", "unit": "worker"}
        with mock.patch.object(driver, "_discover", return_value=cache), \
                mock.patch.object(driver, "_show_side", side_effect=lambda ctx, host, *args: src if host == "box-a" else {"state": "live"}), \
                mock.patch.object(gc.notify, "emit"):
            self.assertEqual(gc._reconcile(self.ctx), [])
            self.assertEqual(gc._reconcile(self.ctx), [])
        decisions = [store.read_json(p) for p in paths.decisions_dir().glob("d-*.json")]
        self.assertEqual(len(decisions), 1)
        self.assertEqual(decisions[0]["asker"], {"kind": "core", "label": "moves"})
        self.assertEqual(decisions[0]["options"], ["Keep box-a", "Keep box-b"])

    def test_retention_preserves_unreconciled_forced_rollback(self):
        self.rec("src", "rolled_back", forced_dest_down="box-b")
        self.clock.advance(86401)
        self.assertEqual(gc.retention(self.ctx), [])
        self.assertIsNotNone(records.load(MID, "src"))
