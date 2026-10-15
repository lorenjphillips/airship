import unittest

from airship.context import Ctx
from airship.errors import AirshipError


class TestCtx(unittest.TestCase):
    def test_lazy_loaders_run_once(self):
        calls = []
        ctx = Ctx(loaders={"cfg": lambda c: calls.append("cfg") or {"self": "x"},
                           "host_id": lambda c: c.cfg["self"]})
        self.assertFalse(ctx.has("cfg"))
        self.assertEqual(ctx.host_id, "x")
        self.assertEqual(ctx.host_id, "x")
        self.assertEqual(calls, ["cfg"])
        self.assertTrue(ctx.has("cfg"))

    def test_explicit_values_and_set(self):
        ctx = Ctx(cfg={"a": 1}, host_id="box-a")
        self.assertEqual((ctx.cfg, ctx.host_id), ({"a": 1}, "box-a"))
        ctx.set("caller", "c")
        self.assertEqual(ctx.caller, "c")
        with self.assertRaises(KeyError):
            ctx.set("nope", 1)

    def test_missing_loader(self):
        with self.assertRaises(AirshipError):
            Ctx().fw

    def test_warnings_are_registered_and_deduped(self):
        ctx = Ctx()
        ctx.warn("model_unverified", "m", "h")
        ctx.warn("model_unverified", "m", "h")
        self.assertEqual(ctx.warnings, [{"code": "model_unverified", "message": "m", "hint": "h"}])
        with self.assertRaises(ValueError):
            ctx.warn("made_up", "x")

    def test_emit_default_is_noop(self):
        Ctx().emit({"type": "log"})
