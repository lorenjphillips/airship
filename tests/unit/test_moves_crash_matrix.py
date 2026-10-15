"""Generated faults around all thirteen phases, run through the production driver."""
import os
import tempfile
import unittest
from unittest import mock

from airship.model import HostConfig
from airship.moves import driver, records
from tests.fakes import FakeClock
from tests.fakes.moves_protocol import DriverCrash, FAULTS, MID, STEPS, ProtocolSimulator


class TestCrashMatrix(unittest.TestCase):
    @staticmethod
    def expected(step, fault):
        if step in ("quiesce", "freeze") and fault in ("refuse", "fail"):
            return 6 if fault == "refuse" else 5
        if step in ("quiesce", "freeze") and fault == "long_unknown" or step == "quiesce" and fault == "long_unknown_after":
            return 7
        if fault == "forced_rollback" and step in ("snapshot", "transfer", "prepare", "fence"):
            return 10
        if fault in ("refuse", "fail") and step in ("snapshot", "prepare", "fence", "start", "verify"):
            return 10
        if fault == "long_unknown" and step in ("snapshot", "transfer", "prepare", "fence"):
            return 10
        if fault == "long_unknown_after" and step in ("freeze", "snapshot", "transfer", "prepare"):
            return 10
        return 0

    def test_generated_matrix(self):
        for step in STEPS:
            for fault in FAULTS:
                with self.subTest(step=step, fault=fault), tempfile.TemporaryDirectory() as root, \
                        mock.patch.dict(os.environ, AIRSHIP_HOME=root), FakeClock().installed() as clock:
                    sim = ProtocolSimulator(clock, step, fault)
                    with mock.patch.object(driver.inventory, "hosts", return_value=[HostConfig(id=h) for h in ("box-a", "box-b")]), \
                            mock.patch.object(driver, "_notify_anomaly"):
                        try:
                            code = sim.start()
                        except DriverCrash:
                            code = 13
                        clock.advance(100)
                        if not records.load(MID, "drive"):
                            # A crash during read-only preflight or before the first durable
                            # reservation is retried as a new request with the same id.
                            code = sim.start()
                        else:
                            code = sim.resume()
                        self.assertEqual(code, self.expected(step, fault))
                        self.assertTrue(sim.injected, (step, fault))
                        self.assertEqual(sim.resume(), code)
                        sim.lose_cache()
                        self.assertEqual(sim.resume(), code)
                        self.assertTrue(all(sum(row.values()) <= 1 for row in sim.ledger))
                        if code in (5, 6, 7, 10):
                            self.assertTrue(sim.live["box-a"])
                            self.assertFalse(sim.live["box-b"])
                        sim.observe()

    def test_release_preserves_changed_workspace(self):
        with tempfile.TemporaryDirectory() as root, mock.patch.dict(os.environ, AIRSHIP_HOME=root), FakeClock().installed() as clock:
            sim = ProtocolSimulator(clock, "release", "crash_before")
            with self.assertRaises(DriverCrash):
                sim.start()
            sim.digest = sim.original = "changed-after-freeze"
            self.assertEqual(sim.resume(), 0)
            self.assertFalse(sim.deleted)

    def test_lost_reply_after_fence_never_revives_source(self):
        with tempfile.TemporaryDirectory() as root, mock.patch.dict(os.environ, AIRSHIP_HOME=root), FakeClock().installed() as clock:
            sim = ProtocolSimulator(clock, "start", "crash_after")
            with self.assertRaises(DriverCrash):
                sim.start()
            self.assertEqual(sim.src["state"], "committing")
            self.assertTrue(sim.live["box-b"])
            self.assertFalse(sim.live["box-a"])
            self.assertEqual(sim.resume(), 0)
