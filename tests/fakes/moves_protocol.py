"""Protocol crash harness: authoritative records, transport faults and a live-copy ledger.

Host work is modelled at the durable edges; the production driver's recovery loop, retry
windows and outcome mapping run unchanged. No process or network is started.
"""
from __future__ import annotations

import copy
import json
from types import SimpleNamespace
from unittest import mock

from airship import errors
from airship.config import Config
from airship.context import Ctx
from airship.model import Envelope, HostConfig
from airship.moves import driver, records
from tests.fakes import FakeTransport

MID = "mv-20300101T000000-worker-a1b2"
STEPS = records.DRIVER_PHASES
FAULTS = ("refuse", "fail", "short_unknown", "long_unknown", "crash_before", "crash_after",
          "source_reboot", "dest_reboot", "take_over", "controller_sleep", "forced_rollback",
          "short_unknown_after", "long_unknown_after")


class DriverCrash(BaseException):
    pass


class ProtocolSimulator:
    def __init__(self, clock, step=None, fault=None):
        self.clock, self.step, self.fault = clock, step, fault
        self.injected = False
        self.src = self.dst = None
        self.live = {"box-a": True, "box-b": False}
        self.digest = "original"
        self.original = self.digest
        self.deleted = False
        self.salvage = []
        self.ledger = []
        self.unknown_until = 0
        self._last_phase = None
        self.transport = FakeTransport()
        self.transport.responses["box-a"] = self.respond
        self.transport.responses["box-b"] = self.respond
        self.cfg = Config(raw={"self": "controller", "hosts": {h: {} for h in ("controller", "box-a", "box-b")},
                               "moves": {"transport_window_s": 8}})
        self.ctx = Ctx(cfg=self.cfg, host_id="controller")
        self.ctx.set("caller", SimpleNamespace(unit=None))
        self.cache = {"id": MID, "src": "box-a", "dst": "box-b", "unit": "worker",
                      "spec": {"name": "worker", "runtime": "fake", "session_id": "same-session"},
                      "opts": {}, "started": self.clock.time(), "report": {}}

    def observe(self):
        self.ledger.append(copy.deepcopy(self.live))
        assert sum(self.live.values()) <= 1, self.ledger
        if not self.src or self.src["state"] != "released":
            assert self.digest == self.original
        if self.deleted:
            assert self.digest == "original"

    def _fault_before(self, step):
        self._last_phase = step
        if self.injected or step != self.step:
            return
        self.injected = True
        if self.fault == "refuse":
            raise errors.refused(f"injected refusal at {step}", "preflight_failed")
        if self.fault == "fail":
            raise errors.internal(f"injected failure at {step}")
        if self.fault in ("short_unknown", "long_unknown"):
            self.unknown_until = self.clock.time() + (2 if self.fault == "short_unknown" else 20)
            raise errors.unreachable(f"injected unknown at {step}")
        if self.fault in ("crash_before", "take_over"):
            raise DriverCrash(step)
        if self.fault == "controller_sleep":
            self.clock.advance(180)
        if self.fault == "source_reboot":
            self.live["box-a"] = False
        if self.fault == "dest_reboot":
            self.live["box-b"] = False
        if self.fault == "forced_rollback" and self.src and self.src["state"] in records.PRE_FENCE:
            records.transition(self.src, "rolling_back")
            self.live["box-a"] = True
            records.transition(self.src, "rolled_back")
            raise DriverCrash(step)
        if self.fault == "forced_rollback" and self.src and self.src["state"] == "committing":
            try:
                records.transition(self.src, "rolling_back")
            except errors.AirshipError:
                assert self.src["state"] == "committing"
            else:
                raise AssertionError("unconfirmed concurrent rollback crossed the fence")

    def _edge(self, rec, target, phase, change=None):
        self._fault_before(phase)
        if change:
            change()
        records.transition(rec, target)
        self.observe()
        if self.step == phase and self.fault in ("short_unknown_after", "long_unknown_after") and not getattr(self, "unknown_after", False):
            self.unknown_after = True
            self.unknown_until = self.clock.time() + (2 if self.fault == "short_unknown_after" else 20)
            raise errors.unreachable("reply lost after durable write")
        if self.step == phase and self.fault == "crash_after" and not self.injected:
            self.injected = True
            raise DriverCrash(phase)
        # crash_after must happen after the first write rather than before it.
        if self.step == phase and self.fault == "crash_after" and self.injected and not getattr(self, "crashed_after", False):
            self.crashed_after = True
            raise DriverCrash(phase)

    def respond(self, host, argv):
        op, args = argv[1], json.loads(argv[3]) if len(argv) > 3 else {}
        try:
            if self.clock.time() < self.unknown_until and op != "show":
                raise errors.unreachable("transport remains unknown")
            data = self._op(host, op, args)
            self.observe()
            return Envelope(command="_move " + op, host=host, ok=True, data=copy.deepcopy(data))
        except errors.AirshipError as exc:
            rec = self.src if op == "export" else self.dst if op in ("prepare", "commit") else None
            if rec and exc.kind != "unreachable":
                rec.update(job_status="failed", error=exc.to_json())
                return Envelope(command="_move " + op, host=host, ok=True, data=copy.deepcopy(rec))
            return Envelope(command="_move " + op, host=host, ok=False, error=exc.to_json())

    def _op(self, host, op, args):
        if op == "check-source":
            self._fault_before("preflight")
            if self.step == "preflight" and self.fault == "crash_after" and not getattr(self, "crashed_after", False):
                self.crashed_after = True
                raise DriverCrash("preflight")
            if self.step == "preflight" and self.fault in ("short_unknown_after", "long_unknown_after") and not getattr(self, "unknown_after", False):
                self.unknown_after = True
                self.unknown_until = self.clock.time() + (2 if self.fault == "short_unknown_after" else 20)
                raise errors.unreachable("preflight reply lost")
            return {"facts": {"spec": self.cache["spec"]}, "checks": []}
        if op == "check-dest":
            return {"facts": {}, "checks": []}
        if op == "show":
            rec = self.src if host == "box-a" else self.dst if host == "box-b" else None
            if rec and args.get("driver") and host == "box-a":
                records._renew(rec, args["driver"])
            if not rec:
                raise errors.not_found("no move", "move_not_found")
            return {rec["side"]: rec}
        if op == "reserve":
            if not self.dst:
                self._fault_before("reserve")
                self.dst = records._new(MID, "dst", "reserved", source="box-a", to="box-b", name="worker", spec=self.cache["spec"])
                if self.step == "reserve" and self.fault == "crash_after":
                    raise DriverCrash("reserve")
                if self.step == "reserve" and self.fault in ("short_unknown_after", "long_unknown_after"):
                    self.unknown_until = self.clock.time() + (2 if self.fault == "short_unknown_after" else 20)
                    raise errors.unreachable("reservation reply lost")
            return self.dst
        if op == "export":
            if not self.src:
                self.src = records._new(MID, "src", "leased", source="box-a", to="box-b", name="worker", spec=self.cache["spec"])
            if self.src["state"] == "leased":
                self._edge(self.src, "quiescing", "quiesce")
            if self.src["state"] == "quiescing":
                self._edge(self.src, "frozen", "freeze", lambda: self.live.update({"box-a": False}))
            if self.src["state"] == "frozen":
                self._edge(self.src, "snapshotted", "snapshot", lambda: self.src.update(manifest_sha256="hash"))
            self.src.setdefault("manifest_sha256", "hash")
            return self.src
        if op == "recv":
            if self.dst["state"] == "reserved":
                self._edge(self.dst, "staged", "transfer")
            return self.dst
        if op == "send":
            return self.src
        if op == "prepare":
            if self.dst["state"] == "staged":
                self._edge(self.dst, "prepared", "prepare")
            return self.dst
        if op == "fence":
            if self.src["state"] == "snapshotted":
                self._edge(self.src, "committing", "fence")
            elif self.src["state"] != "committing":
                raise errors.refused("fence lost", "past_freeze")
            return self.src
        if op == "commit":
            if self.src["state"] != "committing":
                raise errors.refused("source not fenced", "past_freeze")
            if self.dst["state"] == "prepared":
                self._edge(self.dst, "starting", "start", lambda: self.live.update({"box-b": True}))
            if self.dst["state"] == "starting":
                self._edge(self.dst, "verified", "verify", lambda: self.live.update({"box-b": True}))
            if self.dst["state"] == "verified":
                self._edge(self.dst, "live", "go", lambda: self.live.update({"box-b": True}))
            if self.dst["state"] in ("aborted", "expired"):
                raise errors.refused("destination aborted", "past_freeze")
            return self.dst
        if op == "release":
            if self.src["state"] == "committing":
                assert self.dst["state"] in ("verified", "live", "committed")
                self._edge(self.src, "released", "release", lambda: setattr(self, "deleted", self.digest == "original"))
            return self.src
        if op == "finalize":
            if self.dst["state"] == "live":
                self._edge(self.dst, "committed", "finalize")
            return self.dst
        if op == "abort":
            if self.dst and self.dst["state"] not in ("aborted", "expired"):
                if self.dst["state"] in ("verified", "live", "committed"):
                    raise errors.refused("commit point", "past_freeze")
                self._edge(self.dst, "aborted", "abort", lambda: self.live.update({"box-b": False}))
            if self.dst:
                self.dst["abort_complete"] = True
            return self.dst or {}
        if op == "rollback":
            if self.src["state"] != "rolled_back":
                self.src.update(dest_abort_confirmed=args.get("dest_abort_confirmed", False))
                self._edge(self.src, "rolling_back", "rollback")
                self._edge(self.src, "rolled_back", "rollback", lambda: self.live.update({"box-a": True}))
            return self.src
        if op == "cancel":
            if args.get("terminal_error"):
                self.src["terminal_error"] = args["terminal_error"]
            if self.src["state"] != "cancelled":
                self._edge(self.src, "cancelled", "cancel")
            return self.src
        raise AssertionError(op)

    def start(self):
        with self.transport.installed(), mock.patch.object(driver.inventory, "hosts", return_value=[HostConfig(id=h) for h in ("box-a", "box-b")]), \
                mock.patch.object(driver.inventory, "parse_target", return_value=("box-a", "worker")):
            try:
                report, _ = driver._preflight(self.ctx, SimpleNamespace(target="worker", to="box-b"), MID)
            except errors.AirshipError as exc:
                return exc.exit_code
        self.cache["report"] = report
        records.save(MID, "drive", self.cache)
        return self.resume()

    def resume(self):
        with self.transport.installed(), mock.patch.object(records, "lease_live", return_value=False):
            try:
                driver.drive(self.ctx, MID)
                return 0
            except errors.AirshipError as exc:
                return exc.exit_code

    def lose_cache(self):
        from airship import paths
        paths.move_file(MID, ".drive.json").unlink(missing_ok=True)
