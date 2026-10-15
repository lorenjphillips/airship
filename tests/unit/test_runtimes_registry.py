import os
import unittest
from unittest import mock

from airship import runtimes
from airship.errors import AirshipError
from airship.runtimes.base import Runtime
from tests.fakes import FakeRuntime


class TestRegistry(unittest.TestCase):
    def test_names(self):
        self.assertEqual(runtimes.names(), ["claude", "codex"])
        self.assertEqual(runtimes.names(include_stub=True), ["claude", "codex", "stub"])

    def test_get_builtin_adapters(self):
        for n in ("claude", "codex", "stub"):
            rt = runtimes.get(n)
            self.assertIsInstance(rt, Runtime)
            self.assertEqual(rt.name, n)
        self.assertEqual(runtimes.get("codex").caps.refresh_mode, "compact")
        self.assertFalse(runtimes.get("codex").caps.hooks)
        self.assertTrue(runtimes.get("claude").caps.session_id_at_launch)

    def test_unknown(self):
        with self.assertRaises(AirshipError) as cm:
            runtimes.get("shell")
        self.assertEqual(cm.exception.code, "invalid_value")

    def test_register_fake_and_detect(self):
        runtimes.register("fake", FakeRuntime)
        try:
            self.assertIn("fake", runtimes.names())
            with mock.patch.object(type(runtimes.get("claude")), "detect", lambda s, a: False), \
                    mock.patch.object(type(runtimes.get("codex")), "detect", lambda s, a: False):
                self.assertEqual(runtimes.detect("/usr/bin/fake-agent --resume x"), "fake")
                self.assertIsNone(runtimes.detect("vim"))
        finally:
            runtimes.unregister("fake")
        self.assertNotIn("fake", runtimes.names())

    def test_stub_gate(self):
        with mock.patch.dict(os.environ, {"AIRSHIP_TEST": "1"}):
            self.assertTrue(runtimes.stub_enabled())
        with mock.patch.dict(os.environ, {"AIRSHIP_TEST": ""}):
            self.assertFalse(runtimes.stub_enabled())
