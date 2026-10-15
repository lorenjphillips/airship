"""Exercise shared journals, delivery and move fencing for two minutes."""
import concurrent.futures
import json
import os
import subprocess
import threading
import time
import unittest

from airship import errors as airship_errors
from airship.core import state
from unittest import mock
from tests.e2e.harness import Cluster, TornReader, eventually


class ConcurrencyGate(unittest.TestCase):
    watchdog_seconds = 180

    def test_s12_answers_journals_tick_and_move_fence(self):
        cluster = Cluster(os.environ.get("AIRSHIP_E2E_FRAMEWORK", "default"))
        self.addCleanup(cluster.close)
        cluster.install()
        host = cluster.controller
        host.start("planner", "stub", "--role", "orchestrator")
        sid = host.read("state/planner.json")["session_id"]
        stop = threading.Event()
        errors = []
        def loop(argv):
            while not stop.is_set():
                try:
                    reply = host.run(argv)
                    if reply.rc:
                        if argv[0] == "send" and reply.rc == 6:
                            # Sustained producers can exhaust the specified 20-entry outbox.
                            reply.expect(6, "outbox_full")
                            self.assertLessEqual(len(host.read("state/planner.json").get("outbox", [])), 20)
                        else:
                            reply.expect(5, "unit_moving")
                except Exception as exc:
                    errors.append(exc)
                    return
                stop.wait(.3)
        began = time.monotonic()
        with TornReader(cluster), concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            tick = pool.submit(loop, ["tick", "--fast"])
            sender = pool.submit(loop, ["send", "planner", "--text", "queued message", "--queue"])
            try:
                expected = []
                for number in range(20):
                    decision = host.run(["ask", "--question", f"Choice {number}?", "--rec", "Keep it"],
                                        env={"AIRSHIP_UNIT": "planner"}).expect()["decision"]
                    answer = f"  answer {number} λ  "
                    host.run(["answer", decision["id"], "--text", answer, "--operator"]).expect()
                    # cli.md §4.2 strips trailing whitespace before byte-exact relay.
                    message = f"[answer {decision['id']}] Q: {decision['question']} — A: {answer.rstrip()}"
                    expected.append(message)
                    # A queued answer can cross a Stop hook (10s) and a typed
                    # submission (up to 10s). Eight seconds raced those channels
                    # under load even though their native receipt arrived later.
                    def received():
                        self.assertFalse(errors, errors)
                        return any(message in text for text in host.received("planner"))
                    eventually(received, timeout=30)
                while time.monotonic() - began < 60:
                    self.assertFalse(errors, errors)
                    time.sleep(.1)
                # A durable lease is the protocol boundary seen by independent
                # CLI and hook processes; fixtures must use the same atomic lock.
                def lease():
                    with mock.patch.dict(os.environ, AIRSHIP_HOME=str(host.airship)):
                        try:
                            return state.lease("planner", "mv-fixture", "source", "freeze")
                        except airship_errors.AirshipError as exc:
                            if exc.code != "busy":
                                raise
                    return None
                eventually(lease)
                host.run(["send", "planner", "--text", "must not arrive"]).expect(5, "unit_moving")
                received_after_lease = len(host.received("planner"))
                for event in ("SessionEnd", "Stop", "SessionStart"):
                    cp = subprocess.run([host.wrapper, "hook", "stub", event],
                        input=json.dumps({"session_id": sid}), text=True, capture_output=True,
                        env={**host.env, "AIRSHIP_UNIT": "planner"}, cwd=host.home,
                        start_new_session=True, timeout=10)
                    self.assertEqual(cp.returncode, 0, cp.stderr)
                while time.monotonic() - began < 120:
                    self.assertFalse(errors, errors)
                    time.sleep(.1)
                fresh = host.received("planner")[received_after_lease:]
                self.assertNotIn("/clear", fresh)
                self.assertNotIn("must not arrive", fresh)
                self.assertEqual(host.read("state/planner.json")["state"], "frozen")
                received = host.received("planner")
                for message in expected:
                    self.assertEqual(sum(message in text for text in received), 1, message)
            finally:
                stop.set()
                tick.result(timeout=25)
                sender.result(timeout=25)
        self.assertFalse(errors, errors)
