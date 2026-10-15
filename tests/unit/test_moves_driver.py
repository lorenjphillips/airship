"""Driver outcome mapping, transport windows, report wire shape and command semantics."""
import os
import tempfile
import unittest
from types import SimpleNamespace
from unittest import mock

from airship import errors, paths, store, util
from airship.context import Ctx
from airship.model import Envelope, HostConfig
from airship.moves import driver, records
from tests.fakes import FakeClock, FakeTransport
from tests.fakes.moves_protocol import MID, ProtocolSimulator


class TestDriver(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.env = mock.patch.dict(os.environ, AIRSHIP_HOME=self.tmp.name)
        self.env.start()
        self.addCleanup(self.env.stop)
        self.cm = FakeClock().installed()
        self.clock = self.cm.__enter__()
        self.addCleanup(self.cm.__exit__, None, None, None)
        self.sim = ProtocolSimulator(self.clock)
        self.stack = __import__("contextlib").ExitStack()
        self.addCleanup(self.stack.close)
        self.stack.enter_context(self.sim.transport.installed())
        self.stack.enter_context(mock.patch.object(driver.inventory, "hosts", return_value=[HostConfig(id=h) for h in ("box-a", "box-b")]))
        self.stack.enter_context(mock.patch.object(driver.inventory, "parse_target", return_value=("box-a", "worker")))
        self.stack.enter_context(mock.patch.object(records, "lease_live", return_value=False))
        self.ctx = self.sim.ctx

    def pair(self, src, dst):
        self.sim.src = records._new(MID, "src", src, name="worker", source="box-a", to="box-b", spec=self.sim.cache["spec"])
        self.sim.dst = records._new(MID, "dst", dst, name="worker", source="box-a", to="box-b", spec=self.sim.cache["spec"]) if dst else None
        self.sim.live.update({"box-a": src in ("leased", "quiescing", "rolled_back"),
                              "box-b": dst in ("starting", "verified", "live", "committed")})
        records.save(MID, "drive", self.sim.cache)

    def test_destination_unreachable_before_fence_rolls_back(self):
        self.pair("snapshotted", "prepared")
        self.sim.transport.down.add("box-b")
        with self.assertRaises(errors.AirshipError) as ex:
            driver.drive(self.ctx, MID)
        self.assertEqual(ex.exception.exit_code, 10)
        self.assertTrue(self.sim.live["box-a"])
        self.assertEqual(ex.exception.details["cause"], "transient")

    def test_destination_unreachable_after_fence_is_frozen(self):
        self.pair("committing", "starting")
        self.sim.transport.down.add("box-b")
        with self.assertRaises(errors.AirshipError) as ex:
            driver.drive(self.ctx, MID)
        self.assertEqual(ex.exception.exit_code, 11)
        self.assertFalse(self.sim.live["box-a"])
        self.assertEqual(self.sim.src["state"], "committing")

    def test_source_unreachable_after_verify_is_release_pending(self):
        self.pair("committing", "live")
        self.sim.transport.down.add("box-a")
        with self.assertRaises(errors.AirshipError) as ex:
            driver.drive(self.ctx, MID)
        self.assertEqual(ex.exception.exit_code, 12)
        self.assertTrue(self.sim.live["box-b"])
        self.assertFalse(self.sim.live["box-a"])

    def test_destination_unreachable_after_release_succeeds_locally(self):
        self.pair("released", "live")
        self.sim.transport.down.add("box-b")
        result = driver.drive(self.ctx, MID)
        self.assertEqual(result["outcome"], "moved")
        self.assertIn("finalize pending", result["notes"][0])

    def test_unknown_retries_without_rollback(self):
        self.pair("committing", "prepared")
        self.sim.transport.flaky["box-b"] = 2
        self.assertEqual(driver.drive(self.ctx, MID)["outcome"], "moved")
        self.assertNotIn("rollback", [call[2][1] for call in self.sim.transport.calls if call[0] == "call"])
        self.assertIn(2, self.clock.sleeps)
        self.assertIn(4, self.clock.sleeps)

    def test_transfer_exhaustion_rolls_back(self):
        self.pair("snapshotted", "reserved")
        self.sim.src["manifest_sha256"] = "hash"
        bad = Envelope(command="move", host="box-b", ok=False, error=errors.refused("corrupt", "preflight_failed").to_json())
        with mock.patch.object(driver.transport, "pipe", return_value=(bad, bad)) as transfer:
            with self.assertRaises(errors.AirshipError) as ex:
                driver.drive(self.ctx, MID)
        self.assertEqual(ex.exception.exit_code, 10)
        self.assertEqual(transfer.call_count, 3)

    def test_preflight_fail_no_writes_check_still_returns_zero(self):
        def respond(host, argv):
            if argv[1] == "check-source":
                return Envelope(command="move", host=host, ok=True, data={"facts": {"spec": {"name": "worker"}}, "checks": []})
            return Envelope(command="move", host=host, ok=True, data={"facts": {}, "checks": [{"id": "dest.name", "level": "fail",
                                "title": "name taken", "detail": "choose another name", "remedy": "--rename NEW"}]})
        self.sim.transport.responses.update({"box-a": respond, "box-b": respond})
        args = SimpleNamespace(target="worker", to="box-b", detach=True)
        data = driver.cmd_move_check(self.ctx, args)
        self.assertEqual(data["verdict"], "fail")
        self.assertEqual(records._ids(), [])
        with self.assertRaises(errors.AirshipError) as ex:
            driver.cmd_move(self.ctx, args)
        self.assertEqual(ex.exception.exit_code, 6)
        self.assertEqual(ex.exception.details["report"]["verdict"], "fail")
        self.assertEqual(records._ids(), [])

    def test_move_wait_returns_terminal_code_and_timeout(self):
        records.save(MID, "drive", self.sim.cache)
        with self.assertRaises(errors.AirshipError) as ex:
            driver.cmd_move_wait(self.ctx, SimpleNamespace(id=MID, timeout=0.2))
        self.assertEqual(ex.exception.exit_code, 13)
        err = driver._outcome(self.sim.cache, "rolled_back", cause="transient")
        driver._save_terminal(self.sim.cache, err=err)
        with self.assertRaises(errors.AirshipError) as ex:
            driver.cmd_move_wait(self.ctx, SimpleNamespace(id=MID, timeout=None))
        self.assertEqual(ex.exception.exit_code, 10)

    def test_cancel_command_returns_zero_waiter_returns_five(self):
        self.pair("leased", "reserved")
        result = driver.cmd_move_cancel(self.ctx, SimpleNamespace(id=MID))
        self.assertEqual(result["outcome"], "cancelled")
        self.assertEqual(self.sim.src["state"], "cancelled")
        with self.assertRaises(errors.AirshipError) as ex:
            driver.cmd_move_wait(self.ctx, SimpleNamespace(id=MID, timeout=0))
        self.assertEqual(ex.exception.exit_code, 5)

    def test_resume_lease_is_not_taken_by_read_commands(self):
        self.pair("committing", "prepared")
        with mock.patch.object(records, "lease_live", return_value=True):
            with self.assertRaises(errors.AirshipError) as ex:
                driver.cmd_move_resume(self.ctx, SimpleNamespace(id=MID, take_over=False))
        self.assertEqual(ex.exception.code, "move_lease_held")
        self.assertNotIn("driver", self.sim.src)

    def test_report_and_show_match_schemas(self):
        root = paths.home().parent  # schema paths come from the source tree, not this temp home
        from pathlib import Path
        schema_dir = Path(driver.__file__).resolve().parents[1] / "data" / "schemas"
        args = SimpleNamespace(target="worker", to="all")
        report = driver.cmd_move_check(self.ctx, args)
        self.assertEqual(util.schema_errors(store.read_json(schema_dir / "move-report.json"), report), [])
        self.pair("committing", "live")
        data = driver.cmd_move_show(self.ctx, SimpleNamespace(id=MID))
        self.assertEqual(util.schema_errors(store.read_json(schema_dir / "move-show.json"), data), [])
        self.assertIn("src_record", data)
        self.assertIsInstance(data["recovery"], list)

    def test_source_unreachable_before_fence_has_self_heal_remedy(self):
        self.pair("snapshotted", "prepared")
        self.sim.transport.down.add("box-a")
        with self.assertRaises(errors.AirshipError) as ex:
            driver.drive(self.ctx, MID)
        self.assertEqual(ex.exception.exit_code, 11)
        self.assertIsNotNone(ex.exception.details["self_heal_at"])
        self.assertEqual(self.sim.dst["state"], "aborted")

    def test_source_unreachable_during_destination_start_stays_frozen(self):
        self.pair("committing", "starting")
        self.sim.transport.down.add("box-a")
        with self.assertRaises(errors.AirshipError) as ex:
            driver.drive(self.ctx, MID)
        self.assertEqual(ex.exception.exit_code, 11)
        self.assertFalse(self.sim.live["box-a"])

    def test_dry_run_move_returns_plan_without_records(self):
        self.ctx.dry_run = True
        with mock.patch.object(driver, "_spawn") as spawn:
            result = driver.cmd_move(self.ctx, SimpleNamespace(target="worker", to="box-b", detach=False))
            spawn.assert_not_called()
        self.assertTrue(result["dry_run"])
        self.assertEqual(records._ids(), [])

    def test_remote_progress_is_relayed_once(self):
        self.pair("snapshotted", "prepared")
        real = self.sim.transport.responses["box-a"]
        def respond(host, argv):
            env = real(host, argv)
            if argv[1] == "show":
                env.data["events"] = [{"host": host, "phase": "snapshot", "msg": "packed", "status": "info"}]
            return env
        self.sim.transport.responses["box-a"] = respond
        driver._show_side(self.ctx, "box-a", "src", MID)
        driver._show_side(self.ctx, "box-a", "src", MID)
        self.assertEqual([ev["msg"] for ev in records._events(MID)], ["packed"])

    def test_first_export_lost_reply_is_not_reported_as_no_change(self):
        records.save(MID, "drive", self.sim.cache)
        real = self.sim.transport.responses["box-a"]
        def respond(host, argv):
            env = real(host, argv)
            if argv[1] == "export":
                self.sim.transport.down.add("box-a")
                return Envelope(command="_move export", host=host, ok=False,
                                error=errors.unreachable("export reply lost").to_json())
            return env
        self.sim.transport.responses["box-a"] = respond
        with self.assertRaises(errors.AirshipError) as exc:
            driver.drive(self.ctx, MID)
        self.assertEqual(exc.exception.exit_code, 11)
        self.assertEqual(self.sim.src["state"], "snapshotted")
        self.sim.transport.down.clear()
        self.assertEqual(driver.drive(self.ctx, MID)["outcome"], "moved")

    def test_both_hosts_unreachable_after_fence_is_frozen(self):
        self.pair("committing", "starting")
        cache = records.load(MID, "drive")
        cache.update(source_state="committing", dest_state="starting")
        records.save(MID, "drive", cache)
        self.sim.transport.down.update(("box-a", "box-b"))
        with self.assertRaises(errors.AirshipError) as exc:
            driver.drive(self.ctx, MID)
        self.assertEqual(exc.exception.exit_code, 11)

    def test_both_hosts_unreachable_after_verified_is_release_pending(self):
        self.pair("committing", "live")
        cache = records.load(MID, "drive")
        cache.update(source_state="committing", dest_state="live")
        records.save(MID, "drive", cache)
        self.sim.transport.down.update(("box-a", "box-b"))
        with self.assertRaises(errors.AirshipError) as exc:
            driver.drive(self.ctx, MID)
        self.assertEqual(exc.exception.exit_code, 12)

    def test_resume_dispatches_recovery_when_source_is_unreachable(self):
        self.pair("committing", "live")
        self.sim.transport.down.add("box-a")
        with mock.patch.object(driver, "_spawn") as spawn, mock.patch.object(driver, "_wait", return_value={"outcome": "release_pending"}):
            result = driver.cmd_move_resume(self.ctx, SimpleNamespace(id=MID, take_over=False))
        spawn.assert_called_once()
        self.assertEqual(result["outcome"], "release_pending")

    def test_frozen_remedy_uses_the_sources_fractional_self_heal_setting(self):
        src = {"state": "frozen", "self_heal_min": 0.5, "driver": {"beat": 100}}
        err = driver._outcome(self.sim.cache, "frozen", src)
        self.assertEqual(err.details["self_heal_at"], 130)
