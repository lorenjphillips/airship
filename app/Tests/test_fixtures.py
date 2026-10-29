"""Validate synthetic app fixtures against the CLI's published JSON Schemas."""
import json
from pathlib import Path
import sys
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))
from airship import util
from airship.cli import catalog

FIXTURES = ROOT / "app" / "Fixtures"


class FixtureTests(unittest.TestCase):
    def test_status_and_all_notification_permission_activity_shapes(self):
        frames = [json.loads(line)["event"]["data"]
                  for line in (FIXTURES / "status.jsonl").read_text().splitlines()]
        schema = catalog.load_schema("status")
        self.assertEqual(util.schema_errors(schema, {"hosts": frames}), [])
        self.assertEqual({h["permissions"]["mode"] for h in frames}, {"ask", "auto", "unattended"})
        self.assertEqual(next(h["permissions"]["label"] for h in frames if h["permissions"]["mode"] == "unattended"), "Full Access")

    def test_remote_terminal_rows_cover_shell_working_and_waiting(self):
        frames = [json.loads(line)["event"]["data"]
                  for line in (FIXTURES / "status.jsonl").read_text().splitlines()]
        remote = next(frame for frame in frames if frame["id"] == "box-a")
        panes = remote["other"]
        self.assertEqual([pane["activity"] for pane in panes], ["shell", "working", "needs_you"])
        self.assertFalse(panes[0]["adoptable"]["in_place"])
        self.assertIsNone(panes[0].get("runtime"))
        self.assertTrue(panes[1]["runtime"])
        self.assertTrue(panes[2]["blocked"]["fingerprint"])
        self.assertEqual(len({pane["id"] for pane in panes}), 3)

    def test_read_fixtures_match_catalog_data_shapes(self):
        commands = {
            "host-ls": "host ls", "version": "version", "doctor": "doctor",
            "framework-describe": "framework describe", "framework-ls": "framework ls",
            "usage": "usage", "models-ls": "models ls", "models-defaults": "models defaults",
            "host-show": "host show", "move-show": "move show",
            "move-check": "move check", "move-check-dest": "move check",
        }
        commands["programmatic-tree"] = "ls"
        commands["peek-command"] = "peek"
        for name in ("coordinator", "worker", "command", "finished", "orphan"):
            commands["show-" + name] = "show"
        for kind in ("login", "trust", "bypass_confirm", "picker"):
            commands["dialog-" + kind] = "dialog"
        commands["runtimes-sign-in-status"] = "runtimes sign-in-status"
        for runtime in ("claude", "codex"):
            for phase in ("signed_out", "waiting", "signed_in", "failed", "expired", "cancelled"):
                commands["sign-in-" + runtime + "-" + phase] = "runtimes sign-in-status"
        for fixture, name in commands.items():
            with self.subTest(fixture=fixture):
                spec = next(s for s in catalog.COMMANDS if s.name == name)
                schema = catalog.load_schema(spec.output_schema)
                definition = "data_" + "_".join(spec.path)
                if definition in schema.get("$defs", {}):
                    schema = {"$defs": schema["$defs"], "$ref": f"#/$defs/{definition}"}
                envelope = json.loads((FIXTURES / f"{fixture}.json").read_text())
                self.assertEqual(envelope["command"], name)
                self.assertEqual(util.schema_errors(schema, envelope["data"]), [])


    def test_search_pages_match_schema_and_ranges(self):
        schema = catalog.load_schema("search")
        for name in ("search", "search-empty", "search-indexing"):
            page = json.loads((FIXTURES / (name + ".json")).read_text())["data"]
            self.assertEqual(util.schema_errors(schema, page), [])
            for hit in page["results"]:
                for start, end in hit["ranges"]:
                    self.assertEqual(hit["snippet"][start:end].casefold(), "retry")

    def test_first_transcript_can_be_missing_without_activity_evidence(self):
        page = json.loads((FIXTURES / "transcript-awaiting.json").read_text())["data"]
        self.assertEqual(page["events"], [])
        self.assertIsNone(page["session_id"])
        self.assertEqual(page["reason"], "transcript_missing")
        self.assertEqual(util.schema_errors(catalog.load_schema("transcript"), page), [])

    def test_all_usage_states_match_schema(self):
        schema = catalog.load_schema("usage")
        for fixture in FIXTURES.glob("usage-*.json"):
            with self.subTest(fixture=fixture.name):
                self.assertEqual(util.schema_errors(schema, json.loads(fixture.read_text())["data"]), [])


if __name__ == "__main__":
    unittest.main()
