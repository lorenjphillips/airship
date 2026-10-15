import unittest

from airship import errors
from airship.errors import AirshipError


class TestRegistry(unittest.TestCase):
    def test_exit_codes(self):
        self.assertEqual(errors.EXIT["ok"], 0)
        self.assertEqual(errors.EXIT["framework"], 14)
        self.assertEqual(len(set(errors.EXIT.values())), len(errors.EXIT))
        self.assertEqual(sorted(errors.EXIT.values()), list(range(15)))

    def test_each_code_in_exactly_one_kind(self):
        seen = {}
        for kind, codes in errors.CODES.items():
            for c in codes:
                self.assertNotIn(c, seen, f"{c} in {seen.get(c)} and {kind}")
                seen[c] = kind
        self.assertEqual(seen, errors.KIND_OF_CODE)

    def test_spec_samples(self):
        for code, kind in [("draft_in_input", "not_ready"), ("answer_forgery", "refused"),
                           ("operator_only", "refused"), ("operator_flag_required", "usage"),
                           ("needs_unattended", "refused"), ("move_frozen", "frozen"),
                           ("move_lease_held", "in_progress"), ("not_implemented", "internal"),
                           ("stale_hosts", "partial"), ("framework_checks_failed", "framework")]:
            self.assertEqual(errors.kind_for_code(code), kind)

    def test_warning_codes_disjoint_from_nothing_required(self):
        self.assertIn("model_unverified", errors.WARNING_CODES)
        self.assertIn("framework_missing", errors.WARNING_CODES)


class TestRegistryMatchesSpec(unittest.TestCase):
    """errors.py is the cli.md §3 tables, exactly (and 00-architecture §8.2 agrees)."""

    @classmethod
    def setUpClass(cls):
        import re
        from pathlib import Path
        spec = Path(__file__).resolve().parents[2] / "docs" / "spec"
        cls.re = re
        cls.cli = (spec / "cli.md").read_text()
        cls.arch = (spec / "00-architecture.md").read_text()

    def _between(self, text, a, b):
        return text[text.index(a):text.index(b)]

    def test_exit_table(self):
        t = self._between(self.cli, "### 3.1 Table", "### 3.2")
        spec = {k: int(n) for n, k in self.re.findall(r"^\| (\d+) \| `(\w+)` \|", t, self.re.M)}
        self.assertEqual({**spec, "ok": 0}, dict(errors.EXIT))
        t = self._between(self.arch, "### 8.2 Exit codes", "### 8.3")
        arch = {k: int(n) for n, k in self.re.findall(r"^\| (\d+) \| (\w+) \|", t, self.re.M)}
        self.assertEqual(arch, dict(errors.EXIT))

    def test_code_registry(self):
        t = self._between(self.cli, "### 3.2", "Warning codes")
        spec = {kind: tuple(self.re.findall(r"`(\w+)`", codes))
                for kind, codes in self.re.findall(r"^\| `(\w+)` \| (.*) \|$", t, self.re.M)}
        self.assertEqual(spec, {k: tuple(v) for k, v in errors.CODES.items()})

    def test_warning_codes(self):
        t = self._between(self.cli, "Warning codes", "Exit 14 means")
        self.assertEqual(tuple(self.re.findall(r"`(\w+)`", t)), tuple(errors.WARNING_CODES))


class TestAirshipError(unittest.TestCase):
    def test_defaults_and_json(self):
        e = AirshipError("usage", "bad")
        self.assertEqual((e.code, e.exit_code), ("bad_args", 2))
        self.assertEqual(e.to_json(), {"kind": "usage", "code": "bad_args", "message": "bad",
                                       "hint": None, "details": {}})

    def test_code_must_match_kind(self):
        with self.assertRaises(ValueError):
            AirshipError("usage", "x", code="busy")
        with self.assertRaises(ValueError):
            AirshipError("refused", "x")  # no default code for refused
        with self.assertRaises(ValueError):
            AirshipError("ok", "x")

    def test_helpers(self):
        self.assertEqual(errors.not_ready("busy", "busy").exit_code, 5)
        self.assertEqual(errors.refused("no", "operator_only").exit_code, 6)
        self.assertEqual(errors.no_capacity("full").exit_code, 3)
        self.assertEqual(errors.unreachable("down").exit_code, 7)
        amb = errors.ambiguous("two", ["a:x", "b:x"])
        self.assertEqual((amb.exit_code, amb.details["matches"]), (9, ["a:x", "b:x"]))
        c = errors.confirmation_required("needs confirmation", "unattended box-a",
                                         details={"from": "ask"})
        self.assertEqual(c.hint, 'add --confirm "unattended box-a"')
        self.assertEqual(c.details, {"phrase": "unattended box-a", "from": "ask"})
        ni = errors.not_implemented("start")
        self.assertEqual((ni.kind, ni.code, ni.exit_code), ("internal", "not_implemented", 1))

    def test_partial_data_and_round_trip(self):
        e = errors.not_ready("timeout", "timeout", data={"met": False})
        self.assertEqual(e.data, {"met": False})
        back = AirshipError.from_json(e.to_json())
        self.assertEqual((back.kind, back.code, back.message), ("not_ready", "timeout", "timeout"))
        junk = AirshipError.from_json({"kind": "weird", "code": "x", "message": "m"})
        self.assertEqual((junk.kind, junk.code), ("internal", "internal"))
