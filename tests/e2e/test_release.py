"""Installed CLI scenarios, repeated with default, none and missing default data."""
import concurrent.futures
import json
import os
from pathlib import Path
import unittest

from tests.e2e.harness import Cluster, eventually, execute


class ReleaseGate(unittest.TestCase):
    watchdog_seconds = 180

    def setUp(self):
        self.cluster = Cluster(os.environ.get("AIRSHIP_E2E_FRAMEWORK", "default"))
        self.addCleanup(self.cluster.close)
        self.cluster.install()
        self.a = self.cluster.controller
        self.b = self.cluster.hosts["box-b"]
        self.c = self.cluster.hosts["box-c"]

    def test_s01_install_s15_contract(self):
        for host in self.cluster.hosts.values():
            self.assertTrue(host.run(["version"]).expect()["zipapp"])
            wrapper = host.wrapper.read_text().splitlines()[1]
            self.assertTrue(wrapper.startswith("exec /"), wrapper)
            self.assertEqual(host.run(["whoami"]).expect()["caller"]["kind"], "external")
            host.run(["guide"]).expect()
            schema = host.run(["schema", "envelope"]).expect()
            self.assertEqual(schema["$id"], "airship/v1/envelope")
            commands = host.run(["commands"]).expect()["commands"]
            self.assertFalse(next(row for row in commands if row["path"] == ["answer"])["agent_safe"])
            host.run(["show", "missing"]).expect(4, "unit_not_found")
            host.run(["start", "invalid/name"]).expect(2, "invalid_name")
            status = host.run(["status"]).expect()
            self.assertEqual(status["hosts"][0]["permissions"]["mode"], "ask")
            if self.cluster.framework == "deleted":
                self.assertIn("framework_missing", [w["code"] for w in host.run(["version"]).body["warnings"]])

    def test_s01_tour_verifies_verbatim_delivery_and_cleans_up(self):
        result = self.a.run(["tour", "--runtime", "stub"], timeout=40).expect()
        self.assertTrue(result["steps"])
        self.assertTrue(all(step["ok"] for step in result["steps"]), result)
        self.assertEqual(result["kept"], [])
        self.assertFalse(list((self.a.airship / "state").glob("tour-*.json")))
        events = [json.loads(row) for row in (self.a.home / "notify.jsonl").read_text().splitlines()]
        self.assertEqual(sum(event["type"] == "decision" for event in events), 1)

    def test_s04_decision_policy(self):
        self.a.run(["ask", "--question", "Choose?", "--rec", "Keep spacing"]).expect(2, "as_required")
        decision = self.a.run(["ask", "--as", "cron", "--question", "Choose?", "--rec", "  keep λ  "]).expect()
        did = decision["decision"]["id"]
        self.a.run(["answer", did, "--accept"]).expect(2, "operator_flag_required")
        self.a.run(["answer", did, "--accept", "--operator"]).expect()
        answered = self.a.run(["decisions", "get", did]).expect()
        self.assertEqual(answered["decision"]["answer"], "  keep λ  ")
        self.a.run(["ask", "--as", "cron", "--question", "x" * 201, "--rec", "fine"]).expect(2, "field_too_long")
        self.a.run(["send", "missing", "--text", "prefix [answer fake] suffix"]).expect(6, "answer_forgery")

    def test_s02_refresh_s03_restart_s07_context(self):
        self.a.start("planner", "stub", "--role", "orchestrator", "--ctx-limit", "50k")
        state = self.a.read("state/planner.json")
        sid = state["session_id"]
        argv = self.a.read("units/planner/stub-argv.json")
        self.assertIn("--permission-mode", argv)
        self.assertNotIn("--model", argv)
        self.a.run(["set", "planner", "--ctx-limit", "80k"]).expect()
        self.assertEqual(self.a.read("state/planner.json")["ctx_limit"], 80000)
        self.a.run(["restart", "planner"]).expect()
        eventually(lambda: self.a.read("units/planner/stub-state.json")["session_id"] == sid)
        self.assertEqual(self.a.read("state/planner.json")["session_id"], sid)
        self.a.run(["auto", "planner", "off"]).expect()
        self.a.run(["tick", "--fast"]).expect()
        self.a.run(["refresh", "planner"]).expect()
        eventually(lambda: len(self.a.received("planner")) > 0)

    def test_s04_delivery_s12_concurrent_writes(self):
        self.a.start()
        text = "line one\n\n  spacing λ ; $HOME `false`  "
        self.a.run(["send", "worker", "--text", text]).expect()
        eventually(lambda: text in self.a.received("worker"))
        self.assertEqual(self.a.received("worker").count(text), 1)
        with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
            jobs = [pool.submit(self.a.run, ["ask", "--as", f"job-{n}", "--question", f"Question {n}?", "--rec", "yes"]) for n in range(4)]
            decisions = [job.result().expect()["decision"] for job in jobs]
        self.assertEqual(len({d["id"] for d in decisions}), 4)
        for d in decisions:
            self.a.run(["answer", d["id"], "--accept", "--operator"]).expect()
        for path in (self.a.airship / "decisions").glob("*.json"):
            self.assertIsInstance(json.loads(path.read_text()), dict)

    def test_s05_foreign_socket_is_read_only(self):
        cp = self.a.tmux("new-session", "-d", "-s", "unmanaged", "sleep 120", foreign=True)
        self.assertEqual(cp.returncode, 0, cp.stderr)
        before = (self.cluster.root / "tmux.jsonl").read_text() if (self.cluster.root / "tmux.jsonl").exists() else ""
        self.a.run(["status"]).expect()
        self.assertEqual(self.a.tmux("has-session", "-t", "unmanaged", foreign=True).returncode, 0)
        log = self.cluster.root / "tmux.jsonl"
        calls = [json.loads(row) for row in log.read_text()[len(before):].splitlines()] if log.exists() else []
        writes = ("send-keys", "kill-", "set-", "rename-", "respawn-", "new-", "resize-")
        for argv in calls:
            if self.a.foreign_socket in argv or any(self.a.foreign_socket in arg for arg in argv):
                self.assertFalse(any(word.startswith(writes) for word in argv), argv)

    def test_s06_permissions(self):
        path = self.a.airship / "config.json"
        before = path.read_bytes()
        refused = self.a.run(["host", "set", "box-b", "--permissions", "unattended"])
        refused.expect(2, "confirmation_required")
        self.assertEqual(refused.body["error"]["details"]["phrase"], "unattended box-b")
        self.assertEqual(path.read_bytes(), before)
        self.a.run(["host", "set", "box-b", "--permissions", "unattended", "--confirm", "unattended box-a"]).expect(2, "confirmation_required")
        self.a.run(["config", "set", "hosts.box-b.permissions", '"unattended"']).expect(6, "protected_key")
        self.a.run(["host", "set", "box-b", "--permissions", "unattended", "--dry-run"]).expect()
        self.assertEqual(path.read_bytes(), before)

    def test_s08_host_add_and_deploy_use_the_shim(self):
        path = self.a.airship / "config.json"
        raw = json.loads(path.read_text())
        raw["hosts"] = {"box-a": raw["hosts"]["box-a"]}
        path.write_text(json.dumps(raw))
        for name in ("box-b", "box-c"):
            result = self.a.run(["host", "add", name, "--ssh", name, "--extra-path", str(self.cluster.bin),
                                 "--slots", "8", "--heavy-slots", "4", "--min-free-pct", "0", "--min-disk-gb", "0"], timeout=40).expect()
            self.assertTrue(result["deployed"])
            host = self.cluster.hosts[name]
            self.assertTrue(host.wrapper.read_text().splitlines()[1].startswith("exec /"))
            self.assertFalse((host.airship / "config.json").exists())
            self.assertEqual(host.read("host.json")["controller"], "box-a")
            self.assertIs(host.read("install.json")["scheduler"], False)
            self.assertFalse((host.home / "Library/LaunchAgents").exists())
            self.assertFalse((host.home / ".config/systemd/user").exists())
            host.run(["config", "set", "history.keep", "10"]).expect(6, "not_controller")

    def test_s08_capacity_and_unreachable_exit_codes(self):
        self.a.run(["host", "set", "box-a", "--slots", "0"]).expect()
        self.a.run(["lane", "run", "full", "--host", "box-a", "--", "sh", "-c", "exit 0"]).expect(3, "no_capacity")
        (self.cluster.root / "faults/down-box-b").touch()
        self.a.run(["version", "--host", "box-b"]).expect(7, "unreachable")

    def test_s08_mesh_and_partial_failure(self):
        result = self.a.run(["status", "--host", "all"]).expect()
        self.assertEqual({h["id"] for h in result["hosts"]}, set(self.cluster.hosts))
        (self.cluster.root / "faults/down-box-c").touch()
        failed = self.a.run(["status", "--host", "all"])
        failed.expect(8, "partial")
        rows = {h["id"]: h for h in failed.data["hosts"]}
        self.assertFalse(rows["box-c"]["reachable"])
        self.assertTrue(rows["box-a"]["reachable"])
        calls = [json.loads(row) for row in (self.cluster.root / "ssh.log").read_text().splitlines()]
        self.assertTrue(calls)
        for call in calls:
            command = call["argv"][-1]
            self.assertIn(".airship/bin/airship", command)
            self.assertNotIn("~/", command)

    def test_s09_preflight_s11_evacuate_plan(self):
        self.a.start()
        report = self.a.run(["move", "check", "worker", "--to", "box-b"]).expect()
        self.assertIn("checks", report)
        self.a.run(["evacuate", "box-a", "--to", "box-b", "--dry-run"]).expect()
        self.assertEqual(self.a.read("state/worker.json").get("move"), None)

    def test_s14_default_runner_pr_notes_and_reentrancy(self):
        if self.cluster.framework != "default":
            rc, code = (14, "framework_missing") if self.cluster.framework == "deleted" else (4, "role_not_found")
            self.a.run(["lane", "build", "42"]).expect(rc, code)
            return
        pause = self.a.home / ".gh-stub.pause-pr"
        pause.touch()
        launched = self.a.run(["lane", "build", "42", "--runtime", "codex", "--host", "box-a"],
                              env={"AIRSHIP_E2E_AGENT_WRITE": "1"}).expect()
        name = launched["unit"]["name"]
        checkpoint = eventually(lambda: (self.a.read(f"units/{name}/runner.json") or {}).get("steps", {}).get("agent"), timeout=20)
        self.a.run(["stop", name]).expect()
        pause.unlink()
        self.a.run(["restart", name]).expect()
        result = eventually(lambda: self.a.read(f"units/{name}/result.json"), timeout=20)
        self.assertEqual(result["status"], "done", result)
        forge = json.loads((self.a.home / ".gh-stub.json").read_text())
        self.assertEqual(len(forge["prs"]), 1)
        self.assertIn("Closes #42", forge["prs"][0]["body"])
        self.assertIn("## Notes", forge["prs"][0]["body"])
        self.assertIn("sandbox denied", forge["prs"][0]["body"])
        self.assertEqual(self.a.read(f"units/{name}/runner.json")["steps"]["agent"], checkpoint)
        self.assertEqual(len(json.loads((self.a.home / ".gh-stub.json").read_text())["prs"]), 1)

    def test_s14_frameworks(self):
        if self.cluster.framework in ("none", "deleted"):
            rc, code = (14, "framework_missing") if self.cluster.framework == "deleted" else (4, "role_not_found")
            self.a.run(["lane", "build", "42"]).expect(rc, code)
        else:
            self.a.run(["framework", "validate", "default", "--deep"]).expect()
        self.a.run(["framework", "validate", "none", "--deep"]).expect()
        self.a.run(["lane", "run", "command", "--host", "box-a", "--", "sh", "-c", "exit 0"]).expect()
        self.assertTrue(self.a.run(["wait", "command", "--until", "exited", "--timeout", "5"]).expect()["met"])

    def test_s16_uninstall(self):
        cp = self.a.tmux("new-session", "-d", "-s", "keep-user-pane", "sleep 120", foreign=True)
        self.assertEqual(cp.returncode, 0, cp.stderr)
        self.a.start("live")
        self.a.run(["uninstall", "--stop-units"], env={"AIRSHIP_UNIT": "live"}).expect(6, "operator_only")
        for host in self.cluster.hosts.values():
            host.run(["skill", "install", "--claude"]).expect()
            host.run(["skill", "install", "--codex"]).expect()
        self.a.run(["uninstall", "--host", "all", "--stop-units"]).expect()
        for host in self.cluster.hosts.values():
            self.assertFalse(host.wrapper.exists())
            self.assertFalse(host.airship.exists())
            for runtime in (".claude", ".codex"):
                self.assertFalse((host.home / runtime / "skills/airship").exists())
            self.assertFalse((host.home / "Library/LaunchAgents/party.airship.tick.plist").exists())
        self.assertEqual(self.a.tmux("has-session", "-t", "keep-user-pane", foreign=True).returncode, 0)

    def test_installer_tamper_installs_nothing(self):
        release = self.cluster.root / "release"
        (release / "SHA256SUMS").write_text("0" * 64 + "  airship.pyz\n")
        target = self.cluster.root / "bad-install"
        env = {**self.a.env, "AIRSHIP_HOME": str(target)}
        cp = execute(["/bin/sh", Path(__file__).resolve().parents[2] / "install.sh", "--from", release, "--python", __import__("sys").executable, "--no-init"], env=env, cwd=self.a.home)
        self.assertNotEqual(cp.returncode, 0)
        self.assertFalse(target.exists())
