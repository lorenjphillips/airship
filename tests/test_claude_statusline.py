"""Synthetic statusline collection, preservation and credential-free quota aggregation."""
import tests

import json
import os
import shlex
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from airship import config, paths, store, util
from airship.context import Ctx
from airship.core import hooks, state, usage
from airship.model import LaunchSpec
from airship.runtimes.claude.adapter import Claude
from airship.runtimes.claude.statusline import _record, _snapshot
from airship.runtimes.claude.usage import _accounts

NOW = 2000000000
ROOT = Path(__file__).resolve().parents[1]


class StatuslineTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.enterContext(patch.dict(os.environ, {"HOME": str(self.root), "AIRSHIP_HOME": str(self.root / "airship"),
            "CLAUDE_CONFIG_DIR": str(self.root / "claude"), "CODEX_HOME": str(self.root / "codex"),
            "AIRSHIP_UNIT": "sample", "AIRSHIP_LAUNCH_ID": "launch-one", "AIRSHIP_TEST": "1"}))
        self.enterContext(patch("airship.util.now", return_value=NOW))
        self.payload = {"session_id": "session-one", "rate_limits": {
            "five_hour": {"used_percentage": 94.5, "resets_at": NOW + 600},
            "seven_day": {"used_percentage": 48, "resets_at": NOW + 86400}}, "subscription_type": "example-plan",
            "context_window": {"used_percentage": 99, "total_input_tokens": 1234},
            "credentials": {"access_token": "sensitive-example"}, "tokens": "sensitive-example"}
        state.update("sample", runtime="claude", session_id="session-one", launch_id="launch-one")

    def run_cli(self, raw, command=None):
        argv = [sys.executable, "-m", "airship", "hook", "claude", "StatusLine"]
        if command is not None:
            argv.append("--statusline-command=" + command)
        return subprocess.run(argv, input=raw, capture_output=True, timeout=15, cwd=ROOT)

    def test_snapshot_allowlist_and_real_usage_surface(self):
        _record("claude", "sample", "launch-one", self.payload)
        snapshot = state.get("sample")["usage_snapshot"]
        self.assertEqual(set(snapshot), {"plan", "observed_at", "windows"})
        self.assertNotIn("sensitive-example", json.dumps(snapshot))
        self.assertNotIn("tokens", json.dumps(snapshot))
        self.assertEqual(snapshot["windows"][0]["window_minutes"], 300)
        self.assertEqual(snapshot["windows"][1]["window_minutes"], 10080)
        result = usage.host_usage(Ctx(cfg=config.Config(), host_id="local"))
        account = next(row for row in result["accounts"] if row["runtime"] == "claude")
        self.assertEqual(account["plan"], "example-plan")
        self.assertIsNone(account["account"])
        self.assertEqual(account["windows"][0]["used_percent"], 94.5)
        self.assertEqual(account["source"], "local_statusline")

    def test_exact_stdin_stdout_stderr_exit_and_no_envelope(self):
        script = self.root / "user statusline.py"
        script.write_text("import sys\ndata=sys.stdin.buffer.read()\nsys.stdout.buffer.write(b'\\x1b[32m'+data+b'\\x1b[0m\\n\\n')\nsys.stderr.write('user diagnostic\\n')\nsys.exit(7)\n")
        command = shlex.join([sys.executable, str(script)])
        raw = ("  " + json.dumps(self.payload, indent=1) + "\n\n").encode()
        result = self.run_cli(raw, command)
        self.assertEqual(result.returncode, 7)
        self.assertEqual(result.stdout, b"\x1b[32m" + raw + b"\x1b[0m\n\n")
        self.assertEqual(result.stderr, b"user diagnostic\n")
        self.assertIn("usage_snapshot", state.get("sample"))

    def test_context_only_payload_repairs_default_window_through_cli(self):
        payload = json.loads((ROOT / "tests/fixtures/context/claude-extended.json").read_text())
        state.update("sample", ctx_limit=140000, ctx_limit_source="derived:70%", ctx_window=200000)
        result = self.run_cli(json.dumps(payload).encode())
        self.assertEqual((result.returncode, result.stdout), (0, b""))
        saved = state.get("sample")
        self.assertEqual((saved["ctx_window"], saved["ctx_limit"], saved["window_source"]), (1000000, 700000, "observed"))
        self.assertNotIn("usage_snapshot", saved)

    def test_chaining_survives_invalid_payload_missing_unit_and_store_failure(self):
        command = shlex.join([sys.executable, "-c", "import sys;sys.stdout.buffer.write(sys.stdin.buffer.read())"])
        for raw in (b"not json\n", b"[]", json.dumps(self.payload).encode()):
            result = self.run_cli(raw, command)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout, raw)
        adapter = Claude()
        with patch("airship.runtimes.claude.statusline._record", side_effect=OSError("unavailable")):
            result = adapter.statusline(b"raw\n", unit="sample", launch_id="launch-one", command=command)
        self.assertEqual(result.out, "raw\n")
        with patch.dict(os.environ, {"AIRSHIP_UNIT": "absent"}):
            self.assertEqual(self.run_cli(b"raw", command).stdout, b"raw")
        self.assertFalse(paths.unit_state("absent").exists())

    def test_fences_replaced_sessions_launches_moves_and_adopted_units(self):
        for fields, launch_id in [({"session_id": "other"}, "launch-one"), ({}, "old-launch"),
                ({}, None), ({"move": {"role": "source"}}, "launch-one"),
                ({"in_place": True}, "launch-one"), ({"runtime": "stub"}, "launch-one")]:
            with self.subTest(fields=fields, launch_id=launch_id):
                store.write_json(paths.unit_state("sample"), {"name": "sample", "runtime": "claude", "session_id": "session-one", "launch_id": "launch-one", **fields})
                _record("claude", "sample", launch_id, self.payload)
                self.assertNotIn("usage_snapshot", state.get("sample"))

    def test_no_data_partial_windows_reset_stale_and_no_guessed_plan(self):
        self.assertIsNone(_snapshot({"context_window": {"used_percentage": 80}}))
        self.assertIsNone(_snapshot({"rate_limits": {"five_hour": None}}))
        payload = {"rate_limits": {"seven_day": {"used_percentage": 100, "resets_at": NOW - 1}}}
        snapshot = _snapshot(payload)
        self.assertIsNone(snapshot["plan"])
        self.assertEqual(len(snapshot["windows"]), 1)
        account = _accounts([{"usage_snapshot": snapshot}])[0]
        self.assertEqual(account["windows"][0]["state"], "reset_passed")
        self.assertIsNone(account["windows"][0]["used_percent"])
        snapshot = _snapshot(self.payload)
        with patch("airship.util.now", return_value=NOW + 901):
            account = _accounts([{"usage_snapshot": snapshot}])[0]
        self.assertEqual(account["windows"][1]["freshness"], "stale")

    def test_latest_wins_per_account_and_window_without_summing(self):
        first = _snapshot(self.payload)
        first["account"] = "example-a"
        newer = {"account": "example-a", "plan": None, "observed_at": NOW + 5,
                 "windows": [{"id": "seven_day", "used_percent": 55, "observed_at": NOW + 5, "resets_at": NOW + 86400, "window_minutes": 10080}]}
        other = {**first, "account": "example-b"}
        rows = _accounts([{"usage_snapshot": row} for row in (newer, first, other)])
        accounts = {row["account"]: row for row in rows}
        windows = {row["id"]: row for row in accounts["example-a"]["windows"]}
        self.assertEqual(windows["seven_day"]["used_percent"], 55)
        self.assertEqual(windows["five_hour"]["used_percent"], 94.5)
        self.assertEqual(accounts["example-b"]["windows"][1]["used_percent"], 48)
        self.assertIsNone(accounts["example-a"]["plan"])

    def test_stub_native_payload_fixtures_and_collector_pipeline(self):
        from airship.runtimes.stub.adapter import Stub
        directory = ROOT / "tests/fixtures/usage/claude-statusline"
        for fixture in directory.glob("*.json"):
            with self.subTest(fixture=fixture.name):
                record = json.loads(fixture.read_text())
                observed = NOW - (record["observed_ago"] or 0)
                with patch("airship.util.now", return_value=observed):
                    snapshot = _snapshot(record["payload"])
                rows = _accounts([{"usage_snapshot": snapshot}])
                if fixture.stem == "unknown":
                    self.assertEqual(rows[0]["windows"], [])
                elif fixture.stem == "stale":
                    self.assertEqual(rows[0]["windows"][0]["freshness"], "stale")
                elif fixture.stem == "reset-passed":
                    self.assertEqual(rows[0]["windows"][0]["state"], "reset_passed")
                else:
                    self.assertEqual(rows[0]["windows"][0]["state"], "fresh")
        state.update("sample", runtime="stub")
        spec = LaunchSpec("sample", "agent", str(self.root), str(paths.unit_dir("sample")))
        settings = Stub().hook_settings(spec, [sys.executable, "-m", "airship", "hook", "stub"])
        store.write_json(paths.unit_dir("sample") / "settings.json", settings)
        directive = "@usage " + json.dumps(self.payload) + "\n"
        result = subprocess.run([sys.executable, "-m", "airship.runtimes.stub.tui", "-p", "--session-id", "session-one",
            "--settings", str(paths.unit_dir("sample") / "settings.json")], input=directive, text=True,
            capture_output=True, timeout=15, cwd=ROOT)
        self.assertEqual(result.returncode, 0, result.stderr)
        snapshot = state.get("sample")["usage_snapshot"]
        self.assertEqual(snapshot["windows"][0]["used_percent"], 94.5)
        rows = Stub().usage([state.get("sample")])["accounts"]
        self.assertEqual(rows[0]["source"], "local_statusline")

    def test_settings_preserve_user_command_and_display_options(self):
        command = "printf '\\033[32mλ\\033[0m\\n'; cat"
        settings_file = self.root / "claude/settings.json"
        store.write_json(settings_file, {"statusLine": {"type": "command", "command": command, "padding": 2, "refreshInterval": 30}, "theme": "example"})
        before = settings_file.read_bytes()
        settings = Claude().hook_settings(LaunchSpec("sample", "agent", str(self.root), str(paths.unit_dir("sample"))), ["/tmp/space path/airship", "hook", "claude"])
        wrapped = settings["statusLine"]
        self.assertEqual(shlex.split(wrapped["command"]), ["/tmp/space path/airship", "hook", "claude", "StatusLine", "--statusline-command=" + command])
        self.assertEqual(wrapped["padding"], 2)
        self.assertEqual(wrapped["refreshInterval"], 30)
        self.assertEqual(settings_file.read_bytes(), before)
        project = self.root / "project"
        store.write_json(project / ".claude/settings.local.json", {"statusLine": {"type": "command", "command": "printf project"}})
        settings = Claude().hook_settings(LaunchSpec("sample", "agent", str(project), str(paths.unit_dir("sample"))), ["airship", "hook", "claude"])
        self.assertIn("--statusline-command=printf project", shlex.split(settings["statusLine"]["command"]))
