"""Forwarded messages remain values even when their entire text is a CLI flag."""
import os
from unittest import mock

from airship import config, transport
from airship.cli import main
from airship.core import decisions, delivery
from airship.framework.model import Framework
from airship.model import Caller
from tests.unit.test_config_install_config import HomeTest


class ForwardedValues(HomeTest):
    def test_remote_send_and_answer_preserve_option_like_text(self):
        worker = config.Config(raw={"self": "box-a", "hosts": {"box-a": {}}, "framework": "none"})

        def remote(cfg, host, argv, **kwargs):
            self.assertEqual(host, "box-a")
            with mock.patch.dict(os.environ, {"AIRSHIP_FORWARDED": "1"}):
                return main.dispatch(argv, {"cfg": worker, "host_id": "box-a",
                                            "caller": Caller(host="desk"), "fw": Framework.none()})

        for text in ("--help", "-h", "--host", "--dry-run", "--json", "--", "-quoted\n☂ ' $ \\"):
            for command in ("send", "answer"):
                with self.subTest(command=command, text=text):
                    args = (["send", "worker"] if command == "send" else
                            ["answer", "d-0123456789ab", "--operator"])
                    module, function = (delivery, "send") if command == "send" else (decisions, "answer")
                    with mock.patch.object(transport, "call", side_effect=remote), \
                            mock.patch.object(module, function, return_value={"result": "sent"}) as invoked:
                        result = main.dispatch([*args, "--text=" + text, "--host", "box-a"],
                                               {"cfg": self.cfg, "host_id": "desk",
                                                "caller": Caller(host="desk"), "fw": Framework.none()})
                    self.assertTrue(result.ok, result.error)
                    invoked.assert_called_once()
                    passed = invoked.call_args
                    actual = passed.kwargs.get("text", passed.args[2] if len(passed.args) > 2 else None)
                    self.assertEqual(actual, text)

    def test_forwarded_repeatable_values_and_command_argv_stay_distinct(self):
        spec, ns = main.parse(["ask", "--question=--help", "--rec=--json",
                               "--option=--dry-run", "--option=-h", "--as", "check"])
        again, received = main.parse(main._forward_argv(spec, ns))
        self.assertEqual(again.name, "ask")
        self.assertEqual((received.question, received.rec, received.option),
                         ("--help", "--json", ["--dry-run", "-h"]))
        spec, ns = main.parse(["lane", "run", "worker", "--", "tool", "--help", "--host", "literal"])
        again, received = main.parse(main._forward_argv(spec, ns))
        self.assertEqual(again.name, "lane run")
        self.assertEqual(received.argv, ["tool", "--help", "--host", "literal"])
