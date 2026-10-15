"""Record legality and recovery table tests, independent of host services."""
import os
import tempfile
import unittest
from unittest import mock

from airship import errors, paths
from airship.moves import records
from tests.fakes import FakeClock

MID = "mv-20300101T000000-worker-a1b2"


class TestRecords(unittest.TestCase):
    def test_edges(self):
        for side, states, edges in (("src", records.SRC_STATES, records.SRC_EDGES),
                                     ("dst", records.DST_STATES, records.DST_EDGES)):
            for current in states:
                for target in states:
                    rec = {"id": MID, "side": side, "state": current, "dest_abort_confirmed": True}
                    if target in edges.get(current, ()):
                        self.assertEqual(records.transition(rec, target)["state"], target)
                    else:
                        with self.assertRaises(errors.AirshipError):
                            records.transition(rec, target)
                        self.assertEqual(rec["state"], current)

    def test_fence_requires_abort(self):
        rec = {"id": MID, "side": "src", "state": "committing"}
        with self.assertRaises(errors.AirshipError):
            records.transition(rec, "rolling_back")
        rec["forced_dest_down"] = "box-b"
        records.transition(rec, "rolling_back")

    def test_leases(self):
        with FakeClock(100).installed(), mock.patch.object(records, "_node", return_value="test-node"), \
                mock.patch.object(records.procs, "pid_alive", return_value=True):
            rec = {"id": MID}
            records.take_lease(rec, "box-a", 10)
            self.assertTrue(records.lease_live(rec))
            with self.assertRaises(errors.AirshipError) as ex:
                records.take_lease(rec, "box-b", 20)
            self.assertEqual(ex.exception.exit_code, 13)
            self.assertFalse(records.lease_live(rec, now=220))
            records.take_lease(rec, "box-b", 20, take_over=True)
            self.assertEqual(rec["driver"]["pid"], 20)

    def test_atomic_store_and_events(self):
        with tempfile.TemporaryDirectory() as d, mock.patch.dict(os.environ, AIRSHIP_HOME=d):
            rec = records._new(MID, "src", "leased", unit="worker")
            records.save(MID, "src", rec)
            self.assertEqual(records.load(MID, "src"), rec)
            records.append_event(MID, {"phase": "reserve", "msg": "reserved"})
            self.assertEqual(records._events(MID)[0]["msg"], "reserved")
            self.assertEqual(records._ids(), [MID])
            self.assertTrue(paths.move_file(MID, ".lock").exists())

    def test_remote_lease_uses_the_driver_node(self):
        with FakeClock(100).installed(), mock.patch.object(records, "_node", return_value="source-node"), \
                mock.patch.object(records.procs, "pid_alive", return_value=False) as alive:
            rec = {"id": MID, "side": "src"}
            claim = {"host": "controller", "pid": 10, "node": "controller-node"}
            records._renew(rec, claim)
            self.assertEqual(rec["driver"]["node"], "controller-node")
            self.assertTrue(records.lease_live(rec))
            alive.assert_not_called()
            with self.assertRaises(errors.AirshipError) as exc:
                records._renew(rec, {"host": "other", "pid": 20, "node": "other-node"})
            self.assertEqual(exc.exception.code, "move_lease_held")

    def test_legacy_remote_claim_does_not_probe_a_local_pid(self):
        with FakeClock(100).installed(), mock.patch.object(records.procs, "pid_alive") as alive:
            rec = {"id": MID, "side": "src"}
            records._renew(rec, {"host": "controller", "pid": 10})
            self.assertTrue(records.lease_live(rec))
            alive.assert_not_called()

    def test_move_environment_overrides_reach_protocol_timing(self):
        from airship.config import Config
        from airship.context import Ctx
        ctx = Ctx(cfg=Config(raw={"moves": {"verify_s": 20}, "hosts": {"box-a": {"moves": {"verify_s": 10}}}}), host_id="box-a")
        self.assertEqual(records._options(ctx)["verify_s"], 10)
        with mock.patch.dict(os.environ, AIRSHIP_MOVE_VERIFY_S="0.5", AIRSHIP_MOVE_AUTO_RESUME="false"):
            self.assertEqual(records._options(ctx)["verify_s"], 0.5)
            self.assertFalse(records._options(ctx)["auto_resume"])

    def test_every_pair_has_action(self):
        for src in records.SRC_STATES:
            for dst in (None, *records.DST_STATES):
                self.assertIn(records._next_action(src, dst), {
                    "export", "snapshot", "transfer", "prepare", "fence", "commit", "release",
                    "finalize", "cancel", "rollback", "abort_rollback", "abort", "done",
                    "anomaly", "reconcile"})

    def test_commit_point_never_rolls_back(self):
        for dst in ("verified", "live", "committed"):
            self.assertNotIn(records._next_action("committing", dst), ("rollback", "abort_rollback"))
        self.assertEqual(records._next_action("snapshotted", "prepared"), "fence")
        self.assertEqual(records._next_action("committing", "prepared"), "commit")
