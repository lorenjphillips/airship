"""Tick hook text reaches the fake runtime with exactly one core-owned stamp."""
import json
import os
import time
from pathlib import Path
from unittest import mock

from airship.core import state, tick
from airship.framework import loader
from airship.framework.model import TickCheck
from tests.unit.test_inbox import InboxCase


class TestTickStamps(InboxCase):
    def run_tick(self, expected):
        # Fix local time independently of the hook's UTC clock and the test host's zone.
        local = time.struct_time((2000, 1, 1, 13, 29, 0, 5, 1, 0))
        with mock.patch.object(tick.time, "localtime", return_value=local):
            actions = tick.tick(self.ctx)
        self.assertIn({"unit": "planner", "step": "framework", "check": "idle", "result": "sent"}, actions)
        self.assertEqual(self.server.sent, [(self.u.pane_id, expected)])

    def test_bundled_idle_hook_delivers_plain_text_with_one_stamp(self):
        with mock.patch.dict(os.environ, {"HOME": self.temp.name}):
            fw = loader.load({})
            fw.ticks.checks = [check for check in fw.ticks.checks if check.id == "idle"]
            fw.status.exec = None
            self.ctx.set("fw", fw)
            state.update("planner", role="orchestrator", idle_since=1)
            prompt = Path(fw.ticks.checks[0].exec).parent.parent / "prompts" / "tick-idle.md"
            self.run_tick("[airship-tick 13:29 idle] " + prompt.read_text().strip())

    def test_custom_hook_leading_stamps_are_replaced_and_body_is_preserved(self):
        body = "Continue.\nKeep this reference: [airship-tick 20:29 idle]  "
        for prefix in ("", "[airship-tick 20:29 idle] ",
                       "[airship-tick 20:29 old-check] [airship-tick 21:30 idle]\n"):
            with self.subTest(prefix=prefix):
                hook = Path(self.temp.name) / "tick.py"
                response = {"api": 1, "ok": True, "result": {"actions": [
                    {"unit": "planner", "text": prefix + body}]}}
                hook.write_text("import sys\nsys.stdout.write(" + repr(json.dumps(response)) + ")\n")
                self.fw.ticks.checks = [TickCheck("idle", str(hook), applies_to="*")]
                self.server.sent.clear()
                self.clock.advance(3601)
                with mock.patch.dict(os.environ, {"HOME": self.temp.name}):
                    self.run_tick("[airship-tick 13:29 idle] " + body)
