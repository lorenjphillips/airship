"""Mobile protocol and hostile HTTP checks, with no runtimes or native services."""

import tests  # Bootstrap isolation before application imports.

import argparse
import concurrent.futures
import json
import os
from pathlib import Path
import secrets
import signal
import socket
import stat
import sys
import tempfile
import threading
import time
from types import SimpleNamespace
import unittest
from unittest import mock

from airship import config, errors, paths, util
from airship.cli import catalog, envelope, main, mobile
from airship.context import Ctx
from airship.model import Caller


class _Home(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="as-mobile-")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.addCleanup(mock.patch.stopall)
        mock.patch.dict(os.environ, {"HOME": str(self.root), "AIRSHIP_HOME": str(self.root / "state"),
                                    "AIRSHIP_TEST_NO_SERVICES": "1"}).start()


class TestCredentialAndStartup(_Home):
    def test_token_is_private_stable_and_generated_with_256_bits(self):
        with mock.patch.object(mobile.secrets, "token_urlsafe", wraps=secrets.token_urlsafe) as generate:
            token = mobile._token()
            self.assertEqual(mobile._token(), token)
        generate.assert_called_once_with(32)
        self.assertEqual(len(token), 43)
        self.assertEqual(paths.mobile_token_file().read_text(), token + "\n")
        self.assertEqual(stat.S_IMODE(paths.mobile_token_file().stat().st_mode), 0o600)
        self.assertEqual(stat.S_IMODE(paths.home().stat().st_mode), 0o700)

    def test_concurrent_startup_keeps_one_credential(self):
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            tokens = list(pool.map(lambda _: mobile._token(), range(4)))
        self.assertEqual(len(set(tokens)), 1)

    def test_unsafe_or_invalid_token_files_are_refused_without_disclosure(self):
        token = mobile._token()
        path = paths.mobile_token_file()
        for mode, content in ((0o644, token), (0o600, "short"), (0o600, token * 2)):
            with self.subTest(mode=mode, length=len(content)):
                path.write_text(content)
                path.chmod(mode)
                with self.assertRaises(errors.AirshipError) as raised:
                    mobile._token()
                self.assertEqual(raised.exception.code, "mobile_token_invalid")
                self.assertNotIn(token, str(raised.exception))
        path.unlink()
        destination = self.root / "credential"
        destination.write_text(token)
        destination.chmod(0o600)
        path.symlink_to(destination)
        with self.assertRaises(errors.AirshipError):
            mobile._token()
        path.unlink()
        os.mkfifo(path, 0o600)
        with self.assertRaises(errors.AirshipError):
            mobile._token()

    def test_managed_callers_and_missing_operator_flag_cannot_start(self):
        spec = catalog.find("mobile serve")
        self.assertTrue(spec.operator_only)
        self.assertFalse(spec.agent_safe)
        args = argparse.Namespace(operator=True, https_origin="https://controller.example", port=8765)
        for caller, flag, code in ((Caller(kind="unit", unit="worker"), True, "operator_only"),
                                   (Caller(), False, "operator_flag_required")):
            with self.subTest(code=code), mock.patch.object(mobile, "_Server") as server:
                ctx = Ctx(cfg=config.Config(), host_id="local", command="mobile serve")
                ctx.set("caller", caller)
                args.operator = flag
                with self.assertRaises(errors.AirshipError) as raised:
                    mobile.cmd_mobile_serve(ctx, args)
                self.assertEqual(raised.exception.code, code)
                server.assert_not_called()
                self.assertFalse(paths.mobile_token_file().exists())

    def test_dry_run_and_forwarded_start_cannot_bind_or_create_token(self):
        spec, args = main.parse(["mobile", "serve", "--operator", "--https-origin",
                                 "https://controller.example", "--dry-run"])
        ctx = Ctx(host_id="local", dry_run=True, command=spec.name)
        ctx.set("caller", Caller())
        with mock.patch.object(mobile, "_Server") as server:
            plan = mobile.cmd_mobile_serve(ctx, args)
            self.assertEqual(plan["bind"], "127.0.0.1")
            self.assertEqual(plan["port"], 8765)
            self.assertNotIn("token", plan)
            self.assertFalse(paths.mobile_token_file().exists())
            ctx.forwarded = True
            with self.assertRaises(errors.AirshipError):
                mobile.cmd_mobile_serve(ctx, args)
            server.assert_not_called()

    def test_cli_dispatch_enforces_operator_and_rejects_host_routing(self):
        arguments = ["mobile", "serve", "--https-origin", "https://controller.example"]
        overrides = {"cfg": config.Config(), "host_id": "local", "caller": Caller(),
                     "fw": SimpleNamespace(warnings=[], broken=None, roles={})}
        with mock.patch.object(mobile, "_Server") as server:
            result = main.dispatch(arguments, overrides)
            self.assertEqual(result.error["code"], "operator_flag_required")
            overrides["caller"] = Caller(kind="unit", unit="worker")
            result = main.dispatch([*arguments, "--operator"], overrides)
            self.assertEqual(result.error["code"], "operator_only")
            overrides["caller"] = Caller()
            result = main.dispatch([*arguments, "--operator", "--host", "box-a"], overrides)
            self.assertEqual(result.error["code"], "bad_args")
            result = main.dispatch([*arguments, "--operator", "--dry-run"], overrides)
            self.assertTrue(result.ok, result.error)
            doc = catalog.load_schema("mobile")
            self.assertEqual(util.schema_errors(doc["$defs"]["data_mobile_serve"], result.data), [])
            server.assert_not_called()
        self.assertFalse(paths.mobile_token_file().exists())

    def test_startup_and_shutdown_do_not_publish_credential_or_install_services(self):
        events = []
        ctx = Ctx(cfg=config.Config(), host_id="local", command="mobile serve", emit=events.append)
        ctx.set("caller", Caller())
        args = argparse.Namespace(operator=True, port=8765, https_origin="https://controller.example")
        previous = signal.getsignal(signal.SIGTERM)
        with mock.patch.object(mobile, "_Server") as factory:
            factory.return_value.serve_forever.side_effect = KeyboardInterrupt
            with self.assertRaises(KeyboardInterrupt):
                mobile.cmd_mobile_serve(ctx, args)
            factory.assert_called_once()
            self.assertEqual(factory.call_args.args[0], 8765)
            factory.return_value.__exit__.assert_called_once()
        self.assertEqual(signal.getsignal(signal.SIGTERM), previous)
        credential = paths.mobile_token_file().read_text().strip()
        self.assertTrue(events)
        self.assertNotIn(credential, json.dumps(events))
        self.assertNotIn(credential, paths.audit_file().read_text())
        self.assertFalse(paths.install_file().exists())

    def test_origin_and_port_validation(self):
        for origin in ("http://controller.example", "https://user:secret@controller.example",
                       "https://controller.example/path", "https://controller.example?q=secret",
                       "https://controller.example#secret", "https://controller.example?",
                       "https://controller.example#", "https://controller.example:99999",
                       "https://controller.example:0", "https://bad_host.example", "https://x\n.example"):
            with self.subTest(origin=origin), self.assertRaises(errors.AirshipError):
                mobile._origin(origin)
        self.assertEqual(mobile._origin("https://CONTROLLER.example/"), "https://controller.example")
        self.assertEqual(mobile._origin("https://controller.example:443"), "https://controller.example")
        self.assertEqual(mobile._origin("https://controller.example:8443"), "https://controller.example:8443")
        ctx = Ctx(dry_run=True, command="mobile serve")
        ctx.set("caller", Caller())
        for port in (0, -1, 65536):
            with self.subTest(port=port), self.assertRaises(errors.AirshipError):
                mobile.cmd_mobile_serve(ctx, argparse.Namespace(operator=True, port=port,
                                        https_origin="https://controller.example"))


class TestProtocol(_Home):
    def setUp(self):
        super().setUp()
        self.token = secrets.token_urlsafe(32)
        self.calls = []
        self.result = None

        def run(argv):
            self.calls.append(argv)
            if self.result is not None:
                return self.result
            command = "decisions ls" if argv[:2] == ["decisions", "ls"] else argv[0]
            return envelope.ok(command, "local", {"received": True})

        self.server = mobile._Server(0, "https://controller.example", self.token, "local", run)
        self.thread = threading.Thread(target=self.server.serve_forever, kwargs={"poll_interval": 0.01})
        self.thread.start()
        self.addCleanup(self._close)
        self.port = self.server.server_address[1]

    def _close(self):
        self.server.shutdown()
        self.thread.join(timeout=3)
        self.server.server_close()
        self.assertFalse(self.thread.is_alive())

    def _exchange(self, raw):
        with socket.create_connection(("127.0.0.1", self.port), timeout=3) as connection:
            connection.settimeout(3)
            connection.sendall(raw)
            response = bytearray()
            while True:
                try:
                    part = connection.recv(65536)
                except ConnectionResetError:
                    # Oversized rejected requests may still have unread bytes on close.
                    if not response:
                        raise
                    break
                if not part:
                    break
                response.extend(part)
        head, _, body = response.partition(b"\r\n\r\n")
        status = int(head.split(b" ")[1])
        headers = dict(line.decode().split(": ", 1) for line in head.split(b"\r\n")[1:])
        self.assertEqual(int(headers["Content-Length"]), len(body))
        self.assertEqual(headers["Cache-Control"], "no-store")
        self.assertNotIn("Access-Control-Allow-Origin", headers)
        self.assertNotIn(self.token.encode(), response)
        data = json.loads(body)
        self.assertEqual(util.schema_errors(catalog.load_schema("envelope"), data), [])
        return status, headers, data

    def request(self, path="/v1/status", method="GET", data=None, headers=None, body=None):
        if body is None:
            body = json.dumps(data, ensure_ascii=False).encode() if data is not None else b""
        fields = {"Host": "controller.example", "Authorization": "Bearer " + self.token}
        if method == "POST":
            fields.update({"Content-Type": "application/json", "Content-Length": str(len(body))})
        fields.update(headers or {})
        head = f"{method} {path} HTTP/1.1\r\n" + "".join(
            f"{key}: {value}\r\n" for key, value in fields.items() if value is not None)
        return self._exchange(head.encode() + b"\r\n" + body)

    def test_five_routes_reuse_cli_contract_and_preserve_text(self):
        text = "--operator\n exact café 🛫\n  "
        for path, method, data, args in (
            ("/v1/status", "GET", None, ["status", "--host", "all", "--json"]),
            ("/v1/decisions", "GET", None, ["decisions", "ls", "--host", "all", "--json"]),
            ("/v1/peek?target=box-a%3Aplanner", "GET", None,
             ["peek", "box-a:planner", "--lines", "100", "--json"]),
            ("/v1/send", "POST", {"target": "box-a:planner", "text": text},
             ["send", "box-a:planner", "--queue", "--text=" + text, "--json"]),
            ("/v1/answer", "POST", {"host": "box-a", "id": "d-123456abcdef", "text": text},
             ["answer", "d-123456abcdef", "--host", "box-a", "--operator", "--text=" + text, "--json"]),
        ):
            with self.subTest(path=path):
                status, _, result = self.request(path, method, data)
                self.assertEqual(status, 200, result)
                self.assertEqual(self.calls[-1], args)
                spec, parsed = main.parse(args)
                if method == "POST":
                    self.assertEqual(parsed.text, text)
                self.assertEqual(spec.name, result["command"])
        self.assertEqual(len(self.calls), 5)
        self.assertEqual(self.server.server_address[0], "127.0.0.1")

    def test_cli_failures_and_partial_data_are_forwarded_unchanged(self):
        for result in (
            envelope.fail("status", "local", errors.AirshipError("partial", "one host failed",
                          data={"hosts": [{"id": "box-a", "reachable": False}]})),
            envelope.fail("status", "local", errors.refused("operator only", "operator_only")),
        ):
            self.result = result
            status, _, response = self.request()
            self.assertEqual(status, 200)
            self.assertEqual(response, result.to_json())

    def test_protocol_data_shapes_and_unknown_fields_are_forwarded_unchanged(self):
        decision = {"id": "d-123456abcdef", "host": "box-a", "status": "open",
                    "asker": {"kind": "unit", "unit": "planner"}, "question": "Continue?",
                    "recommendation": "Continue exactly as planned.", "options": ["Continue", "Pause"]}
        host = {"id": "box-a", "reachable": True, "units": [{"id": "box-a:planner", "activity": "asked"}],
                "decisions": [decision], "new_optional_field": {"value": True}}
        for path, method, request, command, data in (
            ("/v1/status", "GET", None, "status", {"ts": 1, "hosts": [host]}),
            ("/v1/decisions", "GET", None, "decisions ls", {"decisions": [decision]}),
            ("/v1/peek?target=box-a%3Aplanner", "GET", None, "peek",
             {"unit": "box-a:planner", "host": "box-a", "target": "planner:0", "activity": "asked",
              "lines": ["Exact output", "café 🛫"], "captured_at": 1}),
            ("/v1/send", "POST", {"target": "box-a:planner", "text": "hello"}, "send",
             {"unit": "box-a:planner", "result": "queued", "reason": "busy", "bytes": 5}),
            ("/v1/answer", "POST", {"host": "box-a", "id": decision["id"], "text": decision["recommendation"]},
             "answer", {"decision": {**decision, "status": "answered", "answer": decision["recommendation"]},
                        "delivery": "queued", "reason": "busy"}),
        ):
            with self.subTest(command=command):
                self.result = envelope.ok(command, "local", data)
                status, _, response = self.request(path, method, request)
                self.assertEqual(status, 200)
                self.assertEqual(response, self.result.to_json())

    def test_bearer_required_on_every_route_and_no_token_disclosure(self):
        for path, (method, _) in mobile._ROUTES.items():
            for authorization in (None, "Bearer incorrect", "Basic secret", "Bearer " + self.token + "x"):
                with self.subTest(path=path, authorization=authorization is None):
                    status, _, result = self.request(path, method, headers={"Authorization": authorization})
                    self.assertEqual(status, 401)
                    self.assertEqual(result["error"]["code"], "mobile_unauthorized")
        self.assertEqual(self.calls, [])

    def test_browser_origins_fetch_metadata_and_untrusted_hosts_are_refused(self):
        for headers in ({"Origin": "https://controller.example"}, {"Origin": "null"},
                        {"Sec-Fetch-Site": "same-origin"}, {"Host": "attacker.example"},
                        {"Host": "controller.example.attacker.example"}, {"Host": None}):
            with self.subTest(headers=headers):
                status, _, result = self.request(headers=headers)
                self.assertEqual(status, 403)
                self.assertEqual(result["error"]["code"], "mobile_request_refused")
        self.assertEqual(self.calls, [])
        for host in (f"127.0.0.1:{self.port}", f"localhost:{self.port}", "controller.example:443"):
            self.assertEqual(self.request(headers={"Host": host})[0], 200)

    def test_no_command_endpoint_no_alternate_methods_or_options(self):
        for path, method in (("/v1/exec", "POST"), ("/v1/status", "OPTIONS"),
                             ("/v1/status?host=all", "GET"), ("/v1/status?", "GET"),
                             ("/v1/answer", "GET"), ("//v1/status", "GET"),
                             ("http://controller.example/v1/status", "GET"),
                             ("/v1/status#secret", "GET")):
            with self.subTest(path=path, method=method):
                self.assertGreaterEqual(self.request(path, method)[0], 400)
        self.assertEqual(self.calls, [])

    def test_peek_accepts_only_one_qualified_unit_target(self):
        for query in ("", "target=planner", "target=all:planner", "target=auto:planner",
                      "target=box-a:default:%7", "target=box-a:../secret", "target=-x:planner",
                      "target=box-a:planner&lines=1000", "target=box-a:planner&target=box-b:worker",
                      "target=%FF", "target=box-a%3Aplanner%", "target=box-a:planner%00"):
            with self.subTest(query=query):
                self.assertGreaterEqual(self.request("/v1/peek?" + query)[0], 400)
        self.assertEqual(self.calls, [])

    def test_json_shape_types_and_unicode_are_strict(self):
        good = {"target": "box-a:planner", "text": "hello"}
        invalid = [[], None, {**good, "argv": ["uninstall"]}, {**good, "queue": False},
                   {"target": "box-a:planner"}, {**good, "text": ""}, {**good, "text": " \n"},
                   {**good, "text": True}, {**good, "text": {"text": "hi"}},
                   {**good, "text": "a\0b"}, {**good, "text": "\ud800"},
                   {**good, "target": ["box-a:planner"]}, {**good, "text": "x" * 16385}]
        for data in invalid:
            with self.subTest(type=type(data).__name__):
                body = json.dumps(data).encode()
                self.assertGreaterEqual(self.request("/v1/send", "POST", body=body)[0], 400)
        for body in (b'{"target":"box-a:planner","text":"a","text":"b"}',
                     b'{"target":"box-a:planner","text":NaN}', b"\xff", b"{} trailing",
                     b"[" * 1500):
            self.assertGreaterEqual(self.request("/v1/send", "POST", body=body)[0], 400)
        for data in ({"host": "all", "id": "d-123456abcdef", "text": "yes"},
                     {"host": "box-a", "id": "--accept-all", "text": "yes"},
                     {"host": "box-a", "id": "d-123456abcdef", "accept": True}):
            self.assertGreaterEqual(self.request("/v1/answer", "POST", data)[0], 400)
        self.assertEqual(self.calls, [])

    def test_ambiguous_framing_encodings_and_large_requests_are_rejected(self):
        suffixes = (
            b"Content-Length: 0\r\nContent-Length: 0\r\n", b"Content-Length: 0, 0\r\n",
            b"Content-Length: +0\r\n", b"Content-Length: 00\r\n",
            b"Content-Length: -1\r\n", b"Transfer-Encoding: chunked\r\n",
            b"Content-Length: 0\r\nTransfer-Encoding: identity\r\n",
            b"Content-Encoding: gzip\r\n", b"Expect: 100-continue\r\n",
            b"Authorization: Bearer other\r\n", b"Host: controller.example\r\n",
            b"X-Header: ok\r\n folded: value\r\n", b"Host : controller.example\r\n",
            b"X-Header: secret\x00\r\n", b"Content-Length: 32769\r\n",
        )
        base = (f"GET /v1/status HTTP/1.1\r\nHost: controller.example\r\n"
                f"Authorization: Bearer {self.token}\r\n").encode()
        for suffix in suffixes:
            with self.subTest(suffix=suffix[:30]):
                self.assertGreaterEqual(self._exchange(base + suffix + b"\r\n")[0], 400)
        self.assertGreaterEqual(self._exchange(base + b"X-Large: " + b"x" * 8200 + b"\r\n\r\n")[0], 400)
        for headers in ({"Content-Type": "text/plain"}, {"Content-Type": "app lication/json"},
                        {"Content-Type": "application/json; charset=utf-8;extra=1"}, {"Content-Length": None},
                        {"Content-Length": "1"}, {"Content-Length": "99999999999999999"}):
            self.assertGreaterEqual(self.request("/v1/send", "POST", {}, headers=headers)[0], 400)
        self.assertEqual(self.calls, [])

    def test_timeout_and_uncertain_write_never_retry(self):
        with mock.patch.object(self.server, "_runner", side_effect=mobile._unknown()) as run:
            status, _, data = self.request("/v1/send", "POST", {"target": "box-a:planner", "text": "hi"})
        self.assertEqual(status, 502)
        self.assertEqual(data["error"]["code"], "mobile_outcome_unknown")
        self.assertEqual(data["error"]["details"], {"outcome": "unknown", "retry": False})
        run.assert_called_once()
        with mock.patch.object(mobile, "_REQUEST_SECONDS", 0.05):
            status, _, _ = self._exchange((f"GET /v1/status HTTP/1.1\r\nHost: controller.example\r\n"
                                          f"Authorization: Bearer {self.token}\r\n").encode())
        self.assertEqual(status, 400)

    def test_invalid_or_oversized_runner_response_is_bounded(self):
        for result in (envelope.ok("uninstall", "local", {}),
                       envelope.ok("status", "local", {"large": "x" * mobile._OUTPUT_LIMIT})):
            self.result = result
            status, _, data = self.request()
            self.assertEqual(status, 502)
            self.assertEqual(data["error"]["code"], "mobile_outcome_unknown")

    def test_concurrency_is_bounded(self):
        connections = []
        try:
            for _ in range(mobile._WORKERS):
                connection = socket.create_connection(("127.0.0.1", self.port), timeout=2)
                connections.append(connection)
                connection.sendall(b"GET /v1/status HTTP/1.1\r\n")
            deadline = time.monotonic() + 2
            while self.server._slots._value and time.monotonic() < deadline:
                threading.Event().wait(0.01)
            self.assertEqual(self.server._slots._value, 0)
            with socket.create_connection(("127.0.0.1", self.port), timeout=2) as extra:
                extra.settimeout(2)
                self.assertEqual(extra.recv(1), b"")
        finally:
            for connection in connections:
                connection.close()
        self.assertEqual(self.calls, [])


class TestBoundedRunner(_Home):
    def run_script(self, script, *, timeout=2, output_limit=4096):
        with mock.patch.object(paths, "self_argv", return_value=[sys.executable, "-c", script]), \
                mock.patch.object(mobile, "_COMMAND_SECONDS", timeout), \
                mock.patch.object(mobile, "_OUTPUT_LIMIT", output_limit):
            return mobile._run_cli(["status", "--host", "all", "--json"])

    def test_closed_stdin_discarded_stderr_client_and_envelope(self):
        result = envelope.ok("status", "local", {"hosts": []},
                             [{"code": "hooks_unavailable", "message": "Hooks unavailable", "hint": None}])
        script = ("import sys,os,json; assert sys.stdin.read() == ''; "
                  "assert os.environ['AIRSHIP_CLIENT'] == 'app'; "
                  "assert os.environ['AIRSHIP_TEST_NO_SERVICES'] == '1'; "
                  "sys.stderr.write('private diagnostic'); print(" + repr(json.dumps(result.to_json())) + ")")
        self.assertEqual(self.run_script(script).to_json(), result.to_json())

    def test_timeout_output_overflow_and_malformed_results_are_unknown(self):
        for script in ("import time; time.sleep(5)", "print('x' * 10000)", "print('{}')",
                       "print('private diagnostic')", "print('{\"schema\":\"airship/v2\"}')"):
            with self.subTest(script=script[:30]), self.assertRaises(errors.AirshipError) as raised:
                self.run_script(script, timeout=0.1)
            self.assertEqual(raised.exception.code, "mobile_outcome_unknown")

    def test_duplicate_keys_constants_and_invalid_error_kind_mapping_are_unknown(self):
        bad_error = envelope.fail("status", "local", errors.refused("denied", "operator_only")).to_json()
        bad_error["error"]["code"] = "bad_args"
        invalid = [json.dumps(bad_error),
                   '{"schema":"airship/v1","ok":true,"ok":false,"command":"status","host":"local",'
                   '"data":{},"warnings":[]}',
                   '{"schema":"airship/v1","ok":true,"command":"status","host":"local",'
                   '"data":{"value":NaN},"warnings":[]}']
        for value in invalid:
            with self.subTest(value=value[:40]), self.assertRaises(errors.AirshipError) as raised:
                self.run_script("print(" + repr(value) + ")")
            self.assertEqual(raised.exception.code, "mobile_outcome_unknown")

    def test_exit_code_must_match_envelope(self):
        result = envelope.ok("status", "local", {})
        with self.assertRaises(errors.AirshipError):
            self.run_script("import sys; print(" + repr(json.dumps(result.to_json())) + "); sys.exit(7)")


if __name__ == "__main__":
    unittest.main()
