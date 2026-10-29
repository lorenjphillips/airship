"""Credential-free plan snapshots, token accounting and host routing."""
import tests

import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from airship import config, errors, paths, store, util
from airship.cli import catalog, main, text
from airship.context import Ctx
from airship.core import state, usage
from airship.model import Envelope
from airship.runtimes.claude.usage import _Reader as ClaudeUsage
from airship.runtimes.codex.usage import _Reader as CodexUsage
from airship.runtimes.stub.adapter import Stub
from airship.runtimes.usage import _window
from tests.fakes import FakeTransport

NOW = 2000000000
SESSION = "11111111-1111-1111-1111-111111111111"


class UsageTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.environment = patch.dict(os.environ, {"HOME": str(self.root), "AIRSHIP_HOME": str(self.root / "airship"),
            "CODEX_HOME": str(self.root / "codex"), "CLAUDE_CONFIG_DIR": str(self.root / "claude"), "AIRSHIP_TEST": "1"})
        self.environment.start()
        self.addCleanup(self.environment.stop)
        self.clock = patch("airship.util.now", return_value=NOW)
        self.clock.start()
        self.addCleanup(self.clock.stop)

    def rollout(self, session=SESSION, account="account-a", percent=94, observed=NOW - 30, reset=NOW + 600, bucket="quota", plan="example-plan"):
        path = self.root / "codex/sessions" / ("rollout-test-" + session + ".jsonl")
        path.parent.mkdir(parents=True, exist_ok=True)
        records = [{"type": "session_meta", "payload": {"id": session, "creator_account_id": account}},
            {"type": "event_msg", "timestamp": observed, "payload": {"type": "token_count", "info": {
                "total_token_usage": {"input_tokens": 1000, "cached_input_tokens": 400, "output_tokens": 200}},
                "rate_limits": {"limit_id": bucket, "plan_type": plan,
                    "primary": {"used_percent": percent, "window_minutes": 300, "resets_at": reset},
                    "secondary": {"used_percent": 35, "window_minutes": 10080, "resets_at": NOW + 86400}}}}]
        path.write_text("".join(json.dumps(record) + "\n" for record in records))
        return path

    def test_codex_accounts_latest_observation_and_token_total(self):
        self.rollout()
        self.rollout("22222222-2222-2222-2222-222222222222", percent=10, observed=NOW - 600)
        self.rollout("33333333-3333-3333-3333-333333333333", account="account-b", percent=100)
        result = CodexUsage().usage([{"session_id": SESSION}])
        self.assertEqual(result["sessions"][SESSION]["tokens"], 1200)
        accounts = {row["account"]: row for row in result["accounts"]}
        self.assertEqual(accounts["account-a"]["plan"], "example-plan")
        self.assertEqual(accounts["account-a"]["windows"][0]["used_percent"], 94)
        self.assertEqual(accounts["account-b"]["windows"][0]["used_percent"], 100)
        self.assertEqual(accounts["account-a"]["windows"][1]["window_minutes"], 10080)

    def test_codex_retains_identity_without_limit_snapshot(self):
        path = self.rollout()
        path.write_text(path.read_text().splitlines()[0] + "\n")
        result = CodexUsage().usage([])
        self.assertEqual(result["accounts"][0]["account"], "account-a")
        self.assertEqual(result["accounts"][0]["windows"], [])
        self.assertIsNone(result["accounts"][0]["plan"])

    def test_reset_staleness_unknown_and_invalid_values(self):
        for label, observed, reset, expected in [("near", NOW - 30, NOW + 300, "fresh"),
                ("reset", NOW - 30, NOW - 1, "reset_passed"), ("stale", NOW - 901, NOW + 300, "stale"),
                ("future", NOW + 61, NOW + 300, "stale"), ("unknown", None, None, "unknown")]:
            with self.subTest(label=label):
                window = _window("session", {"used_percent": 100, "resets_at": reset}, observed, NOW)
                self.assertEqual(window["state"], expected)
                if expected == "reset_passed":
                    self.assertIsNone(window["used_percent"])
                    self.assertEqual(window["reported_used_percent"], 100)
        for percent in (-1, 101, "95", True, float("nan")):
            self.assertIsNone(_window("session", {"used_percent": percent}, NOW, NOW)["used_percent"])

    def test_codex_missing_and_malformed_files_never_read_auth(self):
        reader = CodexUsage()
        result = reader.usage([{"session_id": SESSION}])
        self.assertIsNone(result["accounts"][0]["account"])
        self.assertIsNone(result["sessions"][SESSION]["tokens"])
        root = self.root / "codex"
        root.mkdir(parents=True, exist_ok=True)
        (root / "auth.json").write_text("must not read")
        path = self.rollout(account=None, plan=None)
        with path.open("a") as stream:
            stream.write('not-json\n[]\n{"payload":null}\n')
        original_open = Path.open
        def guarded_open(path, *args, **kwargs):
            self.assertNotEqual(path.name, "auth.json")
            return original_open(path, *args, **kwargs)
        with patch.object(Path, "open", guarded_open):
            result = CodexUsage().usage([])
        self.assertIsNone(result["accounts"][0]["account"])
        self.assertIsNone(result["accounts"][0]["plan"])
        self.assertEqual((root / "auth.json").read_text(), "must not read")

    def test_claude_stream_duplicates_incremental_and_partial_line(self):
        path = self.root / "claude/projects/example" / (SESSION + ".jsonl")
        path.parent.mkdir(parents=True)
        def record(identifier, output):
            return {"type": "assistant", "requestId": "request-" + identifier, "timestamp": NOW - 10,
                    "message": {"id": identifier, "usage": {"input_tokens": 10, "output_tokens": output,
                    "cache_read_input_tokens": 20, "cache_creation_input_tokens": 30}}}
        path.write_text(json.dumps(record("message-a", 1)) + "\n" + json.dumps(record("message-a", 5)) + "\n")
        reader = ClaudeUsage()
        sessions = [{"session_id": SESSION, "dir": "/example"}]
        self.assertEqual(reader.usage(sessions)["sessions"][SESSION]["tokens"], 65)
        content = json.dumps(record("message-b", 7))
        with path.open("a") as stream:
            stream.write(content[:20])
        self.assertEqual(reader.usage(sessions)["sessions"][SESSION]["tokens"], 65)
        with path.open("a") as stream:
            stream.write(content[20:] + "\n")
        self.assertEqual(reader.usage(sessions)["sessions"][SESSION]["tokens"], 132)
        result = reader.usage(sessions)
        self.assertIsNone(result["accounts"][0]["plan"])
        self.assertEqual(result["accounts"][0]["windows"], [])
        path.write_text(json.dumps(record("message-c", 2)) + "\n")
        self.assertEqual(reader.usage(sessions)["sessions"][SESSION]["tokens"], 62)

    def test_stub_scenarios_and_partial_host_totals(self):
        adapter = Stub()
        self.assertEqual(adapter.usage([])["accounts"][0]["windows"], [])
        ctx = Ctx(cfg=config.Config(), host_id="local")
        state.update("first", runtime="stub", session_id="one")
        state.update("duplicate", runtime="stub", session_id="one")
        state.update("missing", runtime="stub", session_id="two")
        for scenario, percent, age, reset in [("near", 95, 30, 600), ("reset", 100, 30, -1), ("stale", 80, 1800, 600), ("none", None, None, None)]:
            with self.subTest(scenario=scenario):
                window = _window("session", {"used_percent": percent, "resets_at": NOW + reset if reset is not None else None}, NOW - age if age is not None else None, NOW)
                snapshot = {"accounts": [{"account": None, "plan": None, "windows": [window]}],
                    "sessions": {"one": {"tokens": 42, "observed_at": NOW}}}
                store.write_json(paths.usage_fixture(), snapshot)
                with patch("airship.core.usage.runtimes.names", return_value=["stub"]):
                    result = usage.host_usage(ctx)
                self.assertEqual(result["tokens"], 42)
                self.assertFalse(result["tokens_complete"])
                self.assertEqual(len(result["units"]), 2)
                self.assertEqual(util.schema_errors(catalog.load_schema("usage"), {"hosts": [result]}), [])

    def test_unknown_usage_is_stable_between_status_beats(self):
        ctx = Ctx(cfg=config.Config(), host_id="local")
        first = usage.host_usage(ctx)
        with patch("airship.util.now", return_value=NOW + 5):
            second = usage.host_usage(ctx)
        self.assertEqual(first, second)
        self.assertIsNone(first["observed_at"])
        self.assertIsNone(first["tokens"])

    def test_remote_partial_and_text_unknown(self):
        ctx = Ctx(cfg=config.Config(raw={"self": "local", "hosts": {"local": {}, "box-a": {"ssh": "box-a"}}}), host_id="local")
        fake = FakeTransport({"local": Envelope("usage", "local", data={"hosts": [{"id": "local"}]})})
        fake.down.add("box-a")
        spec, args = main.parse(["usage", "--host", "all"])
        with patch("airship.transport.fanout", fake.fanout):
            with self.assertRaises(errors.AirshipError) as raised:
                main._aggregate(ctx, spec, args)
        self.assertEqual(raised.exception.exit_code, 8)
        self.assertEqual(raised.exception.data["hosts"], [{"id": "local"}])
        self.assertIn("box-a", raised.exception.details["hosts"])
        body = text._usage({"hosts": [{"id": "local", "accounts": [{"runtime": "example", "windows": []}]}]})
        self.assertIn("Plan limits unknown", body)
        self.assertIn("Airship tokens: unknown", body)
        body = text._usage({"hosts": [{"id": "local", "accounts": [{"runtime": "example", "windows": [_window("session", {"used_percent": 94, "resets_at": NOW + 60}, NOW, NOW)]}]}]})
        self.assertIn("94% used", body)
        self.assertIn("resets in 1m", body)
        body = text._usage({"hosts": [{"id": "local", "accounts": [{"runtime": "example", "windows": [
            _window("primary", {"used_percent": 7, "window_minutes": 10080, "resets_at": NOW + 90000}, NOW, NOW),
            _window("secondary", {"used_percent": 40, "window_minutes": 300, "resets_at": NOW + 4000}, NOW, NOW)]}]}]})
        self.assertIn("Weekly · 7% used · resets in 1d 1h", body)
        self.assertIn("5-hour · 40% used · resets in 1h 6m", body)
