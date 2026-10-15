import io
import json
import unittest

from airship import errors
from airship.cli import envelope


class TestEnvelope(unittest.TestCase):
    def test_ok_and_fail_shapes(self):
        ok = envelope.ok("status", "box-a", {"x": 1}, [{"code": "policy_stale", "message": "m", "hint": None}])
        self.assertEqual(ok.to_json()["warnings"][0]["code"], "policy_stale")
        err = errors.not_ready("busy", "busy", hint="retry", data={"partial": True})
        bad = envelope.fail("send", "box-a", err)
        j = bad.to_json()
        self.assertEqual((j["ok"], j["error"]["code"], j["data"]), (False, "busy", {"partial": True}))
        self.assertEqual(bad.exit_code, 5)

    def test_event_line_has_no_ok(self):
        line = envelope.event("move", "studio", {"type": "phase", "phase": "transfer"})
        self.assertNotIn("ok", line)
        self.assertEqual(line["schema"], "airship/v1")

    def test_write_json_and_text(self):
        out, err = io.StringIO(), io.StringIO()
        env = envelope.ok("version", "h", {"v": 1}, [{"code": "config_stale", "message": "stale", "hint": "push"}])
        envelope.write(env, True, out=out, err=err)
        self.assertEqual(json.loads(out.getvalue())["data"], {"v": 1})
        self.assertEqual(err.getvalue(), "")
        out, err = io.StringIO(), io.StringIO()
        envelope.write(env, False, lambda d: "rendered", out=out, err=err)
        self.assertEqual(out.getvalue(), "rendered\n")
        self.assertIn("warning: stale (push)", err.getvalue())
        out, err = io.StringIO(), io.StringIO()
        envelope.write(envelope.fail("x", "h", errors.usage("nope", hint="do this")), False, out=out, err=err)
        self.assertEqual(out.getvalue(), "")
        self.assertIn("error: nope [bad_args]", err.getvalue())
        self.assertIn("hint: do this", err.getvalue())

    def test_write_event(self):
        out, err = io.StringIO(), io.StringIO()
        envelope.write_event(envelope.event("move", "h", {"type": "phase", "phase": "verify", "msg": "ok"}),
                             True, out=out, err=err)
        self.assertEqual(json.loads(out.getvalue())["event"]["phase"], "verify")
        envelope.write_event(envelope.event("move", "h", {"type": "phase", "phase": "verify", "msg": "ok"}),
                             False, out=out, err=err)
        self.assertIn("verify: ok", err.getvalue())
