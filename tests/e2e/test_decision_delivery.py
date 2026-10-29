"""Lost native confirmation must never replay an operator answer on another channel."""
import json
import concurrent.futures
import os
import subprocess
import sys
import unittest

from tests.e2e.harness import Cluster, eventually, execute


class DecisionDelivery(unittest.TestCase):
    watchdog_seconds = 180

    def test_late_confirmation_under_queued_input_load(self):
        cluster = Cluster(os.environ.get("AIRSHIP_E2E_FRAMEWORK", "default"))
        self.addCleanup(cluster.close)
        cluster.install()
        host = cluster.controller
        host.start("asker", "stub", "--role", "orchestrator")
        d = host.run(["ask", "--question", "Late receipt?", "--rec", "Apply once"],
                     env={"AIRSHIP_UNIT": "asker"}).expect()["decision"]
        script = '''import os, sys, time
sys.path.insert(0, os.environ['AIRSHIP_HOME'] + '/lib/airship.pyz')
from airship import runtimes
from airship.cli.main import main
rt = runtimes.get('stub')
original = rt.submitted
def delayed(server, pane, state, t0):
    return time.time() >= t0 + 6 and original(server, pane, state, t0)
rt.submitted = delayed
sys.exit(main(['answer', sys.argv[1], '--accept', '--operator', '--json']))
'''
        with concurrent.futures.ThreadPoolExecutor(1) as pool:
            answer = pool.submit(execute, [sys.executable, "-c", script, d["id"]],
                                 env=host.env, cwd=host.home, timeout=30)
            for _ in range(8):
                host.run(["send", "asker", "--text", "queued producer", "--queue"]).expect()
                host.run(["tick", "--fast"]).expect()
            result = answer.result()
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertEqual(json.loads(result.stdout)["data"]["delivery"], "sent")
        host.run(["tick"]).expect()
        self.assertTrue(host.run(["decisions", "get", d["id"]]).expect()["decision"]["delivered"])
        message = f"[answer {d['id']}] Q: Late receipt? — A: Apply once"
        self.assertEqual(host.received("asker").count(message), 1)

    def test_accepted_answer_reconciles_lost_acknowledgements_without_replay(self):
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
                confirmed = host.run(["decisions", "get", d["id"], "--wait", "0"]).expect()["decision"]
                self.assertTrue(confirmed["delivered"])
                self.assertIsNone(confirmed["delivery_hint"])
                for client in ("cli", "app"):
                    host.run(["answer", d["id"], "--accept", "--operator"],
                             env={"AIRSHIP_CLIENT": client}).expect(6, "already_answered")
                host.run(["answer", "--accept-all", "--operator"]).expect()
                self.assertEqual(sum(message in text for text in host.received("asker")), 1)
                self.assertEqual(cp.returncode, 0, cp.stdout)
                self.assertEqual(json.loads(cp.stdout)["data"]["delivery"], "sent")
                listed = host.run(["decisions", "ls"]).expect()["decisions"]
                self.assertNotIn(d["id"], [row["id"] for row in listed])
                status = host.run(["status"]).expect()
                self.assertFalse(any(row["id"] == d["id"] for h in status["hosts"] for row in h["decisions"]))
                host.run(["tick", "--fast"]).expect()
                self.assertEqual(sum(message in text for text in host.received("asker")), 1)

    def test_missing_receipt_stays_fenced_without_another_enter(self):
        cluster = Cluster(os.environ.get("AIRSHIP_E2E_FRAMEWORK", "default"))
        self.addCleanup(cluster.close)
        cluster.install()
        host = cluster.controller
        host.start("asker", "stub", "--role", "orchestrator")
        d = host.run(["ask", "--question", "No receipt?", "--rec", "Apply once"],
                     env={"AIRSHIP_UNIT": "asker"}).expect()["decision"]
        script = '''import os, sys
sys.path.insert(0, os.environ['AIRSHIP_HOME'] + '/lib/airship.pyz')
from airship import errors, runtimes
from airship.cli.main import main
def uncertain(server, pane, text):
    server.send_text(pane, text, paste=True, enter=False)
    raise errors.not_ready('Submission acknowledgement lost', 'not_submitted')
runtimes.get('stub').send = uncertain
sys.exit(main(['answer', sys.argv[1], '--accept', '--operator', '--json']))
'''
        result = execute([sys.executable, "-c", script, d["id"]], env=host.env, cwd=host.home, timeout=30)
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertEqual(json.loads(result.stdout)["data"]["delivery"], "unconfirmed")
        for args in (["tick", "--fast"], ["tick"], ["answer", "--accept-all", "--operator"]):
            host.run(args).expect()
        host.run(["answer", d["id"], "--accept", "--operator"]).expect(5, "decision_delivery_unknown")
        host.run(["decisions", "get", d["id"], "--wait", "0"]).expect(5, "decision_delivery_unknown")
        row = next(row for h in host.run(["status"]).expect()["hosts"] for row in h["decisions"] if row["id"] == d["id"])
        self.assertIn("Terminal", row["delivery_hint"])
        host.run(["decisions", "resolve", d["id"], "--operator"]).expect()
        host.run(["tick", "--fast"]).expect()
        self.assertFalse(any(f"[answer {d['id']}]" in text for text in host.received("asker")))
