import json
import unittest
from importlib import resources

from airship import errors, util
from airship.cli import catalog


def _refs(node, out):
    if isinstance(node, dict):
        if "$ref" in node:
            out.append(node["$ref"])
        for v in node.values():
            _refs(v, out)
    elif isinstance(node, list):
        for v in node:
            _refs(v, out)
    return out


class TestSchemas(unittest.TestCase):
    def test_every_schema_present_and_well_formed(self):
        files = {p.name for p in resources.files("airship.data").joinpath("schemas").iterdir()
                 if p.name.endswith(".json")}
        self.assertEqual(files, {f"{n}.json" for n in catalog.SCHEMA_NAMES})
        for name in catalog.SCHEMA_NAMES:
            with self.subTest(schema=name):
                doc = catalog.load_schema(name)
                self.assertEqual(doc["$schema"], "https://json-schema.org/draft/2020-12/schema")
                self.assertEqual(doc["$id"], f"airship/v1/{name}")
                for ref in _refs(doc, []):
                    self.assertTrue(ref.startswith("#/$defs/"), ref)
                    self.assertIn(ref.split("/")[-1], doc.get("$defs", {}), ref)

    def test_error_codes_schema_matches_registry(self):
        doc = catalog.load_schema("error-codes")
        self.assertEqual(doc["x-exit"], errors.EXIT)
        self.assertEqual(doc["x-codes"], {k: list(v) for k, v in errors.CODES.items()})
        self.assertEqual(doc["x-warnings"], list(errors.WARNING_CODES))

    def test_envelope_schema(self):
        doc = catalog.load_schema("envelope")
        ok = {"schema": "airship/v1", "ok": True, "command": "status", "host": "box-a",
              "data": {}, "warnings": []}
        bad = {"schema": "airship/v1", "ok": False, "command": "send", "host": "box-a",
               "error": {"kind": "not_ready", "code": "draft_in_input", "message": "m",
                         "hint": "retry", "details": {}}, "data": None, "warnings": []}
        self.assertEqual(util.schema_errors(doc, ok), [])
        self.assertEqual(util.schema_errors(doc, bad), [])
        self.assertTrue(util.schema_errors(doc, {**bad, "error": {**bad["error"], "code": "made_up"}}))
        self.assertTrue(util.schema_errors(doc, {**ok, "schema": "airship/v2"}))

    def test_spec_examples_validate(self):
        unit = catalog.load_schema("unit")
        sample = {"id": "box-a:planner", "name": "planner", "host": "box-a", "role": "orchestrator",
                  "caps": {"refresh": True, "inbox": True, "restart": True, "oneshot": False},
                  "runtime": "claude", "activity": "working", "blocked": None,
                  "permissions": {"mode": "ask", "source": "host", "matches_host": True},
                  "move": None, "tags": {}}
        self.assertEqual(util.schema_errors(unit, sample), [])
        decision = catalog.load_schema("decision")
        d = {"id": "d-7f3a2c91be04", "host": "box-a", "asker": {"kind": "unit", "unit": "planner"},
             "created": 1792000000, "status": "open", "question": "Ship?", "recommendation": "Yes",
             "options": ["Yes", "No"], "answer": None, "delivery": "pane", "delivered": False,
             "delivered_via": None}
        self.assertEqual(util.schema_errors(decision, d), [])
        check = catalog.load_schema("check")
        c = {"id": "dest.permissions", "area": "dest", "level": "warn", "title": "t",
             "command": ["airship", "host", "set"], "operator_only": True, "leavable": False}
        self.assertEqual(util.schema_errors(check, c), [])

    def test_read_commands_have_data_defs(self):
        for spec in catalog.COMMANDS:
            if spec.effects == "read" and not spec.internal:
                doc = catalog.load_schema(spec.output_schema)
                self.assertIn("data_" + "_".join(spec.path), doc.get("$defs", {}), spec.name)

    def test_schemas_are_json(self):
        for name in catalog.SCHEMA_NAMES:
            text = resources.files("airship.data").joinpath("schemas", f"{name}.json").read_text()
            json.loads(text)
