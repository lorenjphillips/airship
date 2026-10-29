import argparse
import json
import os
from pathlib import Path
import sys
import subprocess
import tempfile
import time
from types import SimpleNamespace
import unittest
from unittest import mock

from airship import config, errors, paths, store, util
from airship.host import _context
from airship.cli import catalog, main
from airship.runtimes import setup
from airship.runtimes.claude.adapter import Claude
from airship.runtimes.codex.adapter import Codex
from airship.runtimes.stub.adapter import Stub
from airship.model import Caller, Envelope
from tests.fakes.transport import FakeTransport


class TestSignIn(unittest.TestCase):
    def setUp(self):
        temporary = self.enterContext(tempfile.TemporaryDirectory())
        self.root = Path(temporary)
        self.enterContext(mock.patch.dict(os.environ, {
            "HOME": temporary, "AIRSHIP_HOME": str(self.root / "control"), "AIRSHIP_TEST": "1",
            "CLAUDE_CONFIG_DIR": str(self.root / "claude"), "CODEX_HOME": str(self.root / "codex"),
        }))
        self.ctx = SimpleNamespace(dry_run=False)

    def args(self, **values):
        return argparse.Namespace(**{"runtime": "stub", "attempt": None, "code": None, "cancel": False, **values})

    def start(self):
        with mock.patch.object(util, "spawn_detached", return_value=900001):
            return setup.cmd_sign_in(self.ctx, self.args())

    def test_start_is_idempotent_and_dry_run_does_not_create_an_attempt(self):
        with mock.patch.object(util, "spawn_detached", return_value=900001) as spawn:
            first = setup.cmd_sign_in(self.ctx, self.args())
            second = setup.cmd_sign_in(self.ctx, self.args())
        self.assertEqual(first, second)
        self.assertEqual(first["state"], "starting")
        self.assertEqual(spawn.call_count, 1)
        self.assertEqual(util.schema_errors(catalog.load_schema("sign-in"), first), [])
        saved = paths.sign_in_file("stub").read_bytes()
        self.ctx.dry_run = True
        setup.cmd_sign_in(self.ctx, self.args(attempt=first["attempt"], cancel=True))
        setup.cmd__sign_in(self.ctx, self.args(attempt=first["attempt"]))
        self.assertEqual(paths.sign_in_file("stub").read_bytes(), saved)

    def test_explicit_sign_in_can_refresh_a_conflicting_signed_in_check(self):
        store.write_json(paths.sign_in_file("stub-account"), {"logged_in": True})
        with mock.patch.object(_context, "_spawn", return_value=True):
            result = setup.cmd_sign_in(self.ctx, self.args())
        self.assertEqual(result['state'], 'starting')
        self.assertTrue(result['attempt'])

    def test_worker_finishes_stub_flow_and_clears_browser_details(self):
        first = self.start()
        outcome = setup.cmd__sign_in(self.ctx, self.args(attempt=first["attempt"]))
        self.assertEqual(outcome, {"state": "signed_in"})
        snapshot = setup.cmd_sign_in_status(self.ctx, self.args())
        self.assertEqual(snapshot["state"], "signed_in")
        self.assertTrue(snapshot["logged_in"])
        self.assertIsNone(snapshot["url"])
        self.assertIsNone(snapshot["device_code"])
        self.assertFalse(paths.sign_in_pipe("stub", first["attempt"]).exists())
        with mock.patch.object(util, "run_terminal_flow") as runner:
            self.assertEqual(setup.cmd__sign_in(self.ctx, self.args(attempt=first["attempt"])), {})
            runner.assert_not_called()

    def test_worker_requires_native_status_even_after_a_zero_exit(self):
        first = self.start()
        with mock.patch.object(util, "run_terminal_flow", return_value="completed"):
            self.assertEqual(setup.cmd__sign_in(self.ctx, self.args(attempt=first["attempt"])), {"state": "failed"})

    def test_cancel_requires_current_attempt_and_worker_acknowledges(self):
        first = self.start()
        with self.assertRaises(errors.AirshipError) as caught:
            setup.cmd_sign_in(self.ctx, self.args(cancel=True, attempt="old-attempt"))
        self.assertEqual(caught.exception.code, "sign_in_changed")
        cancelled = setup.cmd_sign_in(self.ctx, self.args(cancel=True, attempt=first["attempt"]))
        self.assertEqual(cancelled["state"], "cancelling")
        with mock.patch.object(util, "run_terminal_flow") as runner:
            self.assertEqual(setup.cmd__sign_in(self.ctx, self.args(attempt=first["attempt"])), {"state": "cancelled"})
            runner.assert_not_called()

    def test_missing_attempt_and_stub_gate(self):
        for values in ({"cancel": True}, {"code": "sample"}, {"attempt": "old-attempt"}):
            with self.assertRaises(errors.AirshipError) as caught:
                setup.cmd_sign_in(self.ctx, self.args(**values))
            self.assertEqual(caught.exception.code, "bad_args")
        with mock.patch.dict(os.environ, {"AIRSHIP_TEST": ""}):
            with self.assertRaises(errors.AirshipError) as caught:
                setup.cmd_sign_in_status(self.ctx, self.args())
            self.assertEqual(caught.exception.code, "stub_disabled")

    def test_code_goes_only_to_pipe_and_never_to_state_or_errors(self):
        first = self.start()
        code = "return-code-value#attempt-state-value"
        with mock.patch.object(Stub, "sign_in_input", return_value=code + "\n"), mock.patch.object(util, "write_pipe") as write:
            setup.cmd_sign_in(self.ctx, self.args(attempt=first["attempt"], code=code))
            write.assert_called_once_with(paths.sign_in_pipe("stub", first["attempt"]), code + "\n")
        self.assertNotIn(code, paths.sign_in_file("stub").read_text())
        with mock.patch.object(Stub, "sign_in_input", return_value=code + "\n"), mock.patch.object(util, "write_pipe", side_effect=OSError(code)):
            with self.assertRaises(errors.AirshipError) as caught:
                setup.cmd_sign_in(self.ctx, self.args(attempt=first["attempt"], code=code))
        self.assertNotIn(code, json.dumps(caught.exception.to_json()))

    def test_expired_attempt_hides_url_and_old_worker_cannot_overwrite_new_attempt(self):
        first = self.start()
        store.update_json(paths.sign_in_file("stub"), lambda document: document.update(expires_at=0, url="https://example.invalid/sign-in"))
        self.assertEqual(setup.cmd_sign_in_status(self.ctx, self.args())["state"], "expired")
        self.assertIsNone(setup.cmd_sign_in_status(self.ctx, self.args())["url"])
        def replaced(*args, **kwargs):
            store.update_json(paths.sign_in_file("stub"), lambda document: document.update(attempt="replacement", state="starting"))
            return "failed"
        store.update_json(paths.sign_in_file("stub"), lambda document: document.update(expires_at=util.now() + 600))
        with mock.patch.object(util, "run_terminal_flow", side_effect=replaced):
            setup.cmd__sign_in(self.ctx, self.args(attempt=first["attempt"]))
        self.assertEqual(store.read_json(paths.sign_in_file("stub"))["state"], "starting")

    def test_managed_context_failure_never_uses_shell_auth(self):
        from airship.host import tmux
        server = SimpleNamespace(running=lambda: True, _sock=["-L", "airship-test-context"])
        with mock.patch.object(tmux, "Server", return_value=server), mock.patch.object(tmux, "_invoke", return_value=util.Proc(1, "", "failed")), mock.patch.object(util, "run") as shell:
            self.assertIsNone(Claude().sign_in_status())
            shell.assert_not_called()

    def test_worker_uses_managed_context_when_available(self):
        with mock.patch.object(_context, "_spawn", return_value=True) as managed, mock.patch.object(util, "spawn_detached") as fallback:
            result = setup.cmd_sign_in(self.ctx, self.args())
        self.assertEqual(result['state'], 'starting')
        self.assertIn('_sign-in', managed.call_args.args[0])
        fallback.assert_not_called()

    def test_sign_in_worker_runs_in_server_bootstrap_without_a_pane(self):
        from airship.host import tmux
        server = SimpleNamespace(running=lambda: True, _sock=["-L", "airship-test-sign-in"])
        with mock.patch.object(tmux, "Server", return_value=server), \
             mock.patch.object(tmux, "_invoke", return_value=util.Proc(0, "", "")) as invoke, \
             mock.patch.object(util, "spawn_detached") as shell:
            started = setup.cmd_sign_in(self.ctx, self.args())
        self.assertEqual(started["state"], "starting")
        socket, argv = invoke.call_args.args
        self.assertEqual(socket, server._sock)
        self.assertEqual(argv[:2], ["run-shell", "-b"])
        self.assertIn("_sign-in stub", argv[2])
        self.assertIn("AIRSHIP_HOME=", argv[2])
        self.assertNotIn("new-session", argv)
        shell.assert_not_called()

    def test_failed_managed_worker_launch_does_not_fall_back_to_shell(self):
        from airship.host import tmux
        server = SimpleNamespace(running=lambda: True, _sock=["-L", "airship-test-sign-in"])
        with mock.patch.object(tmux, "Server", return_value=server), \
             mock.patch.object(tmux, "_invoke", return_value=util.Proc(1, "", "unavailable")), \
             mock.patch.object(util, "spawn_detached") as shell:
            with self.assertRaises(errors.AirshipError):
                setup.cmd_sign_in(self.ctx, self.args())
        shell.assert_not_called()
        self.assertEqual(store.read_json(paths.sign_in_file("stub"))["state"], "failed")

    def test_native_plan_and_status_are_adapter_owned(self):
        for adapter, help_text, argv in ((Claude(), "Usage: claude auth login", ["claude", "auth", "login"]),
                                         (Codex(), "--device-auth", ["codex", "login", "--device-auth"])):
            with mock.patch.object(util, "run", return_value=util.Proc(0, help_text, "")):
                self.assertEqual(adapter.sign_in_plan()["argv"], argv)
        with mock.patch.object(util, "run", return_value=util.Proc(0, "old CLI", "")):
            with self.assertRaises(errors.AirshipError) as caught:
                Codex().sign_in_plan()
            self.assertEqual(caught.exception.code, "sign_in_unsupported")
        for result, expected in ((util.Proc(0, '{"loggedIn":true,"accessToken":"discard-me"}', ""), True),
                                 (util.Proc(1, '{"loggedIn":false}', ""), False),
                                 (util.Proc(124, "", "discard-me"), None)):
            with mock.patch.object(_context, "_run", return_value=result):
                self.assertIs(Claude().sign_in_status(), expected)
        for result, expected in ((util.Proc(0, "", "Logged in using ChatGPT"), True),
                                 (util.Proc(1, "", "Not logged in"), False),
                                 (util.Proc(124, "", "discard-me"), None)):
            with mock.patch.object(_context, "_run", return_value=result):
                self.assertIs(Codex().sign_in_status(), expected)

    def test_only_complete_official_urls_and_codes_are_published(self):
        url = "https://claude.ai/oauth/authorize?code=true&state=synthetic-state&code_challenge=challenge"
        self.assertEqual(Claude().sign_in_update(url + "\nPaste code here > "), {"url": url, "input_required": True})
        self.assertEqual(Claude().sign_in_update(url), {})
        current = "https://claude.com/cai/oauth/authorize?code=true&client_id=synthetic&response_type=code&state=synthetic-state"
        self.assertEqual(Claude().sign_in_update("If the browser didn't open, visit: " + current + "\r\nPaste code here if prompted > "),
                         {"url": current, "input_required": True})
        self.assertNotIn("url", Claude().sign_in_update(current.replace("/cai/oauth", "/oauth") + "\n"))
        for invalid in (url + "&access_token=discard-me", url.replace("claude.ai", "claude.ai.attacker.invalid"),
                        url.replace("code=true", "code=discard-me")):
            self.assertNotIn("url", Claude().sign_in_update(invalid + "\n"))
        codex_output = "https://auth.openai.com/codex/device\n\x1b[32mABCD-EFGHI\x1b[0m\nsecret=discard-me\n"
        self.assertEqual(Codex().sign_in_update(codex_output), {"url": "https://auth.openai.com/codex/device", "device_code": "ABCD-EFGHI"})
        self.assertEqual(Codex().sign_in_update("https://auth.openai.com/codex/device?token=discard-me\n"), {})
        for code in ("key-value", "return-code#state\nmore", "return-code#state-value extra"):
            with self.assertRaises(errors.AirshipError):
                Claude().sign_in_input(code)

    def test_spawn_failure_does_not_leave_an_active_attempt(self):
        with mock.patch.object(util, "spawn_detached", side_effect=OSError("discard-me")):
            with self.assertRaises(errors.AirshipError) as caught:
                setup.cmd_sign_in(self.ctx, self.args())
        self.assertNotIn("discard-me", str(caught.exception))
        self.assertEqual(store.read_json(paths.sign_in_file("stub"))["state"], "failed")

    def test_remote_start_status_code_and_cancel_use_existing_transport(self):
        configuration = config.Config(raw={"self": "desk", "hosts": {"desk": {}, "box-a": {"ssh": "worker"}}}, implicit=False)
        overrides = {"cfg": configuration, "host_id": "desk", "caller": Caller(host="desk")}
        transport = FakeTransport({"box-a": Envelope(command="runtimes sign-in", host="box-a", ok=True, data={"state": "waiting"})})
        commands = [
            ["runtimes", "sign-in", "stub"],
            ["runtimes", "sign-in-status", "stub"],
            ["runtimes", "sign-in", "claude", "--attempt", "attempt", "--code", "synthetic-code#synthetic-state"],
            ["runtimes", "sign-in", "stub", "--attempt", "attempt", "--cancel"],
        ]
        with transport.installed():
            for command in commands:
                envelope = main.dispatch([*command, "--host", "box-a", "--json"], ctx_overrides=overrides)
                self.assertTrue(envelope.ok, envelope.error)
                self.assertEqual(transport.calls[-1][1], "box-a")
                self.assertEqual(transport.calls[-1][2][:len(command)], command)
            transport.down.add("box-a")
            unreachable = main.dispatch(["runtimes", "sign-in-status", "stub", "--host", "box-a"], ctx_overrides=overrides)
            self.assertEqual(unreachable.error["code"], "unreachable")
        self.assertFalse(paths.sign_in_file("stub").exists())

    def test_invalid_return_input_is_rejected_before_remote_transport(self):
        configuration = config.Config(raw={"self": "desk", "hosts": {"desk": {}, "box-a": {"ssh": "worker"}}}, implicit=False)
        overrides = {"cfg": configuration, "host_id": "desk", "caller": Caller(host="desk")}
        transport = FakeTransport()
        with transport.installed():
            envelope = main.dispatch(["runtimes", "sign-in", "claude", "--host", "box-a", "--attempt", "current", "--code", "not-a-browser-return-code"], ctx_overrides=overrides)
        self.assertEqual(envelope.error["code"], "invalid_value")
        self.assertEqual(transport.calls, [])
        self.assertNotIn("not-a-browser-return-code", json.dumps(envelope.to_json()))

    def test_detached_cli_stub_flow_completes_without_native_runtime_or_terminal(self):
        root = Path(__file__).resolve().parents[2]
        completed = subprocess.run([sys.executable, "-m", "airship", "runtimes", "sign-in", "stub", "--json"],
                                   stdin=subprocess.DEVNULL, capture_output=True, text=True, cwd=root, timeout=15)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        started = json.loads(completed.stdout)
        self.assertEqual(started["data"]["state"], "starting")
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            current = store.read_json(paths.sign_in_file("stub"), {})
            if current.get("state") not in {"starting", "waiting"}:
                break
            time.sleep(0.1)
        self.assertEqual(current["state"], "signed_in")
        self.assertNotIn("ABCD-EFGH", paths.log_file("sign-in.log").read_text())

    def test_attempt_files_cannot_collide_with_unit_state(self):
        self.assertNotEqual(paths.sign_in_file("stub"), paths.unit_state("sign-in-stub"))


class TestTerminalFlow(unittest.TestCase):
    def test_private_tty_input_is_not_echoed_and_native_output_is_drained(self):
        with tempfile.TemporaryDirectory() as temporary:
            pipe = Path(temporary) / "return-code.pipe"
            received = []
            secret = "synthetic-return-code"
            sent = False
            def output(chunk):
                nonlocal sent
                received.append(chunk)
                if not sent and "ready" in "".join(received):
                    sent = True
                    util.write_pipe(pipe, secret + "\n")
            program = "import os,sys; assert sys.stdin.isatty(); os.write(1,b'ready\\n'); assert sys.stdin.readline().strip()==sys.argv[1]; os.write(1,b'done\\n')"
            result = util.run_terminal_flow([sys.executable, "-c", program, secret], env={}, input_path=pipe,
                                            output=output, continuing=lambda: True, timeout=5)
            self.assertEqual(result, "completed")
            self.assertNotIn(secret, "".join(received))
            self.assertIn("done", "".join(received))
            self.assertFalse(pipe.exists())

    def test_timeout_and_cancellation_reap_the_child(self):
        for timeout, continuing, expected in ((0.1, lambda: True, "expired"), (5, lambda: False, "cancelled")):
            with tempfile.TemporaryDirectory() as temporary:
                pipe = Path(temporary) / "input.pipe"
                result = util.run_terminal_flow([sys.executable, "-c", "import time; time.sleep(60)"], env={},
                                                input_path=pipe, output=lambda chunk: None, continuing=continuing, timeout=timeout)
                self.assertEqual(result, expected)
                self.assertFalse(pipe.exists())
