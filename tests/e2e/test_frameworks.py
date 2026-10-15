"""User frameworks and hook failure policy through the installed release."""
import json
import os
import unittest

from tests.e2e.harness import Cluster, eventually


class UserFrameworkGate(unittest.TestCase):
    watchdog_seconds = 90

    def setUp(self):
        self.cluster = Cluster(os.environ.get("AIRSHIP_E2E_FRAMEWORK", "default"))
        self.addCleanup(self.cluster.close)
        self.cluster.install()
        self.host = self.cluster.controller

    def framework(self, name, broken=False):
        root = self.host.airship / "frameworks" / name
        (root / "bin").mkdir(parents=True)
        runner = root / "bin/fix.sh"
        runner.write_text('#!/bin/sh\nif [ "${1:-}" = describe ]; then\n'
            ' printf \'{"api":1,"ok":true,"result":{"hooks":[],"version":"1.0.0"}}\\n\'; exit 0\nfi\n'
            'printf \'{"status":"done","summary":"fixture fixed"}\\n\' > "$AIRSHIP_UNIT_DIR/result.json"\n')
        runner.chmod(0o700)
        role = {"kind": "lane", "summary": "Fixture fix", "ref": {"type": "text", "help": "problem"},
                "name": "fix-{{slug}}", "runtime": "none", "cwd": {"strategy": "caller"}, "run": "bin/fix.sh"}
        if broken:
            (root / "bin/crash.py").write_text("raise SystemExit(1)\n")
            role["resolve"] = "bin/crash.py"
        (root / "framework.json").write_text(json.dumps({"api": 1, "name": name, "version": "1.0.0",
            "summary": "Fixture framework", "requires_core": ">=1.0,<2", "extends": "none", "roles": {"fix": role}}))
        return root

    def test_s14_quickfix_runner(self):
        self.framework("quickfix")
        self.host.run(["framework", "validate", "quickfix", "--deep"]).expect()
        self.host.run(["framework", "use", "quickfix"]).expect()
        launched = self.host.run(["lane", "fix", "login test times out", "--host", "box-a"]).expect()
        name = launched["unit"]["name"]
        result = eventually(lambda: self.host.read(f"units/{name}/result.json"))
        self.assertEqual(result, {"status": "done", "summary": "fixture fixed"})

    def test_s14_broken_hook_failure_policy(self):
        self.framework("broken-hooks", broken=True)
        self.host.run(["framework", "validate", "broken-hooks", "--deep"]).expect(14, "framework_checks_failed")
        self.host.run(["framework", "use", "broken-hooks"]).expect()
        self.host.run(["lane", "fix", "fixture", "--host", "box-a"]).expect(14, "framework_hook_failed")
