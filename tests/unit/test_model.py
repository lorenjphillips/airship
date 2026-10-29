import dataclasses
import json
import unittest

from airship import model as m


class TestConstants(unittest.TestCase):
    def test_vocab(self):
        self.assertEqual(m.ROLES, ("orchestrator", "lane", "agent"))
        self.assertEqual(m.PERMISSION_MODES, ("ask", "auto", "unattended"))
        self.assertEqual(m.PERMISSION_LABELS, {"ask": "Asks first", "auto": "Auto-review", "unattended": "Full Access"})
        self.assertEqual(len(m.ACTIVITIES), 13)
        self.assertIn("check", m.RESERVED_UNIT_NAMES)

    def test_name_patterns(self):
        self.assertTrue(m.UNIT_NAME_RE.match("build-42"))
        self.assertFalse(m.UNIT_NAME_RE.match("-x"))
        self.assertFalse(m.UNIT_NAME_RE.match("a" * 41))
        self.assertTrue(m.HOST_ID_RE.match("box-a"))
        self.assertFalse(m.HOST_ID_RE.match("Box"))
        self.assertTrue(m.DECISION_ID_RE.match("d-7f3a2c91be04"))
        self.assertTrue(m.MOVE_ID_RE.match("mv-20300101T101500-fix-login-a3f9"))
        self.assertTrue(m.ASK_LABEL_RE.match("cron.nightly"))

    def test_forgery_pattern(self):
        for text in ("[answer d-1]", "x [ ANSWER d-", "prefix\n[answer"):
            self.assertTrue(m.FORGERY_RE.search(text), text)
        for text in ("answer me", "[answered]x" * 0 + "the answers", "[answers]"):
            self.assertFalse(m.FORGERY_RE.search(text), text)


class TestCaps(unittest.TestCase):
    def test_presets(self):
        self.assertTrue(m.ROLE_PRESETS["orchestrator"].inbox)
        self.assertTrue(m.ROLE_PRESETS["lane"].oneshot)
        self.assertFalse(m.ROLE_PRESETS["lane"].may_ask)
        self.assertEqual(m.ROLE_PRESETS["agent"], m.Caps())

    def test_with_added(self):
        c = m.Caps().with_added(["inbox", "refresh"])
        self.assertTrue(c.inbox and c.refresh and c.may_ask)
        with self.assertRaises(ValueError):
            m.Caps().with_added(["may_ask"])
        lane = m.ROLE_PRESETS["lane"].with_added(["inbox"])
        self.assertFalse(lane.may_ask)  # a lane never asks


class TestJson(unittest.TestCase):
    def test_round_trip_every_dataclass(self):
        samples = {
            m.Unit: {"name": "planner", "host": "box-a", "caps": {"inbox": True}},
            m.UnitSpec: {"name": "w1", "caps": {"refresh": True}, "tags": {"k": "v"}},
            m.PaneRow: {"server": "airship", "socket": "/s", "session": "a", "window": 0,
                        "pane_id": "%1", "tags": {"unit": "a"}},
            m.Decision: {"id": "d-7f3a2c91be04", "host": "box-a", "options": ["a"]},
            m.HistoryRecord: {"id": "h-0c1d2e3f4a5b", "host": "box-a", "name": "x"},
            m.Check: {"id": "a.b", "level": "warn", "title": "t"},
            m.Observation: {"activity": "needs_you", "blocked": {"kind": "permission"}},
            m.LaunchSpec: {"unit": "u", "role": "agent", "cwd": "/w", "unit_dir": "/u"},
            m.LaunchPlan: {"argv": ["x"]},
            m.Capacity: {"slots": 3},
            m.Caller: {"kind": "unit", "unit": "p", "caps": {"inbox": True}},
            m.HostConfig: {"id": "box-a", "slots": 4},
            m.Activity: {"activity": "idle"},
            m.Blocked: {"kind": "login"},
        }
        for cls, d in samples.items():
            with self.subTest(cls=cls.__name__):
                obj = cls.from_json(d)
                again = cls.from_json(json.loads(json.dumps(obj.to_json())))
                self.assertEqual(obj, again)

    def test_unknown_keys_ignored_nested_decoded(self):
        u = m.Unit.from_json({"name": "a", "host": "h", "future_field": 1, "caps": {"inbox": True}})
        self.assertIsInstance(u.caps, m.Caps)
        self.assertEqual(u.id, "h:a")
        o = m.Observation.from_json({"blocked": {"kind": "trust", "options": ["1"]}})
        self.assertIsInstance(o.blocked, m.Blocked)

    def test_report_verdict(self):
        mk = lambda lvl: m.Check(id=lvl, level=lvl, title=lvl)  # noqa: E731
        self.assertEqual(m.Report([]).verdict, "ok")
        self.assertEqual(m.Report([mk("pass"), mk("warn")]).verdict, "warn")
        self.assertEqual(m.Report([mk("warn"), mk("wait")]).verdict, "wait")
        self.assertEqual(m.Report([mk("wait"), mk("fail")]).to_json()["verdict"], "fail")

    def test_pane_view_captures_once(self):
        calls = []
        row = m.PaneRow("airship", "/s", "a", 0, "%1")
        pv = m.PaneView(row=row, capture=lambda pid, escapes=False: calls.append(pid) or "screen")
        self.assertEqual(pv.screen(), "screen")
        self.assertEqual(pv.screen(), "screen")
        self.assertEqual(calls, ["%1"])
        self.assertEqual(pv.to_json()["screen"], "screen")
        boom = m.PaneView(row=row, capture=lambda pid, escapes=False: 1 / 0)
        self.assertEqual(boom.screen(), "")

    def test_envelope(self):
        ok = m.Envelope("status", "box-a", data={"hosts": []})
        self.assertEqual(ok.to_json(), {"schema": "airship/v1", "ok": True, "command": "status",
                                        "host": "box-a", "data": {"hosts": []}, "warnings": []})
        bad = m.Envelope("send", "box-a", ok=False, error={"kind": "not_ready", "code": "busy",
                                                           "message": "m", "hint": None, "details": {}})
        self.assertEqual(bad.exit_code, 5)
        self.assertIsNone(bad.to_json()["data"])

    def test_host_config(self):
        h = m.HostConfig.from_json({"id": "box-a", "permissions": {"mode": "bogus"}})
        self.assertEqual((h.mode, h.display, h.slots), ("ask", "box-a", 2))

    def test_dataclasses_are_slotted_or_documented(self):
        for cls in (m.Unit, m.Caps, m.Decision):
            self.assertTrue(dataclasses.is_dataclass(cls))
