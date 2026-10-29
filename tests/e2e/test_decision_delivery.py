"""Lost native confirmation must never replay an operator answer on another channel."""
import json
import subprocess
import sys
import unittest

from tests.e2e.harness import Cluster, eventually, execute


class DecisionDelivery(unittest.TestCase):
    watchdog_seconds = 180

    def test_uncertain_native_answer_never_replays(self):
        cluster = Cluster("default")
        self.addCleanup(cluster.close)
        cluster.install()
        host = cluster.controller
        host.start("asker", "stub", "--role", "orchestrator")
        for fault in ("transport", "missing_confirmation"):
            with self.subTest(fault=fault):
                # The actual stub agent asks from its managed pane.
                host.run(["send", "asker", "--text", "@ask Proceed? | Yes"]).expect()
                d = eventually(lambda: next((d for d in host.run(["decisions", "ls"]).expect()["decisions"]
                                            if d["status"] == "open"), None))
                eventually(lambda: host.read("units/asker/stub-state.json")["status"] == "idle"
                           and host.read("state/asker.json").get("state") == "idle", timeout=20)
                # Patch only the answering CLI process, after native input has reached
                # the real disposable pane. Hooks and later CLIs run unmodified.
                script = '''import os, sys
sys.path.insert(0, os.environ['AIRSHIP_HOME'] + '/lib/airship.pyz')
from airship import errors, runtimes
from airship.cli.main import main
rt = runtimes.get('stub')
if sys.argv[1] == 'transport':
    original = rt.send
    def lost_ack(*args):
        original(*args)
        raise errors.internal('native input acknowledgement lost')
    rt.send = lost_ack
else:
    rt.submitted = lambda *args: False
sys.exit(main(['answer', sys.argv[2], '--text', 'Apply once', '--operator', '--json']))
'''
                cp = execute([sys.executable, "-c", script, fault, d["id"]],
                             env=host.env, cwd=host.home, timeout=25)
                message = f"[answer {d['id']}] Q: Proceed? — A: Apply once"
                eventually(lambda: message in host.received("asker"))
                # Attempt every later delivery channel before checking the receipt count.
                host.run(["tick", "--fast"]).expect()
                host.run(["tick"]).expect()
                host.run(["send", "asker", "--text", "@echo later turn"]).expect()
                eventually(lambda: host.read("units/asker/stub-state.json")["status"] == "idle"
                           and host.read("state/asker.json").get("state") == "idle", timeout=20)
                sid = host.read("state/asker.json")["session_id"]
                for event in ("Stop", "SessionStart"):
                    # Hook stdin is deliberately a synthetic payload for this unit only.
                    hook = subprocess.run([host.wrapper, "hook", "stub", event],
                        input=json.dumps({"session_id": sid}), text=True, capture_output=True,
                        env={**host.env, "AIRSHIP_UNIT": "asker"}, cwd=host.home, timeout=15)
                    self.assertEqual(hook.returncode, 0, hook.stderr)
                    self.assertNotIn(message, hook.stdout)
                self.assertEqual(sum(message in text for text in host.received("asker")), 1)
                host.run(["decisions", "get", d["id"]]).expect()
                host.run(["decisions", "get", d["id"], "--wait", "0"]).expect(5, "decision_delivery_unknown")
                for client in ("cli", "app"):
                    host.run(["answer", d["id"], "--accept", "--operator"],
                             env={"AIRSHIP_CLIENT": client}).expect(5, "decision_delivery_unknown")
                host.run(["answer", "--accept-all", "--operator"]).expect()
                self.assertEqual(sum(message in text for text in host.received("asker")), 1)
                self.assertEqual(cp.returncode, 5, cp.stdout)
                self.assertEqual(json.loads(cp.stdout)["error"]["code"], "decision_delivery_unknown")
                listed = host.run(["decisions", "ls"]).expect()["decisions"]
                unknown = next(row for row in listed if row["id"] == d["id"])
                self.assertEqual(unknown["status"], "delivery_unknown")
                self.assertIn("Terminal", unknown["delivery_hint"])
                status = host.run(["status"]).expect()
                self.assertTrue(any(row["id"] == d["id"] and row["status"] == "delivery_unknown"
                                    for h in status["hosts"] for row in h["decisions"]))
                host.run(["decisions", "resolve", d["id"], "--operator"]).expect()
                host.run(["tick", "--fast"]).expect()
                self.assertEqual(sum(message in text for text in host.received("asker")), 1)
