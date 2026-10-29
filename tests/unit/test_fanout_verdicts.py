"""Answered command failures must retain their data and their actual cause."""
import io
import json
import queue
from unittest import mock

from airship import errors, paths, store, transport, util
from airship.cli import catalog, text
from airship.core import status
from airship.install import doctor, hosts
from airship.model import Check, Envelope, Report
from tests.unit.test_cli_framework_hardening import Isolated


class TestFanoutVerdicts(Isolated):
    def report(self, level="fail"):
        return Report([Check("runtime.claude.login", level, "claude: not logged in",
                             detail="not logged in (session context)",
                             remedy="airship runtimes sign-in claude")])

    def response(self, command, host, *, data=None, error=None):
        return Envelope(command, host, ok=error is None, data=data,
                        error=error.to_json() if error else None)

    def test_doctor_local_failed_verdict_and_unreachable_peer(self):
        # Exercise real threaded local dispatch plus simulated SSH failure.
        with mock.patch.object(doctor, "doctor", return_value=self.report()), \
             mock.patch.object(transport.subprocess, "run", return_value=util.Proc(255, b"", b"offline")):
            result = self.dispatch("doctor", "--host", "all")
        self.assertEqual(result.exit_code, 8)
        self.assertEqual(result.error["details"]["unreachable"], ["box-a", "box-b"])
        self.assertEqual(result.data["verdict"], "fail")
        self.assertEqual(result.data["checks"][0]["id"], "local.runtime.claude.login")
        rendered = text.render("doctor", result.data)
        self.assertIn("fail: local: claude: not logged in", rendered)
        self.assertNotIn("local is unreachable", rendered)
        self.assertIn("not logged in (session context)", rendered)
        for check in result.data["checks"]:
            self.assertEqual(util.schema_errors(catalog.load_schema("check"), check), [])

    def test_doctor_remote_failed_verdict_is_not_partial(self):
        failed = self.response("doctor", "box-a", data=self.report().to_json(),
                               error=errors.refused("Needs login", "requirement_missing"))
        # Decode a real wire envelope with exit 6, rather than turning it into an SSH error.
        decoded = transport._decode("box-a", ["doctor"], json.dumps(failed.to_json()), 6)
        for level, verdict, exit_code in (("pass", "ok", 0), ("warn", "warn", 0), ("fail", "fail", 6)):
            report = self.report(level).to_json()
            answered = decoded if level == "fail" else self.response("doctor", "box-a", data=report)
            with self.subTest(level=level), mock.patch.object(transport, "fanout", return_value={
                    "local": self.response("doctor", "local", data=Report([]).to_json()), "box-a": answered}):
                result = self.dispatch("doctor", "--host", "all")
            self.assertEqual(result.exit_code, exit_code)
            self.assertEqual(result.data["verdict"], verdict)
            self.assertEqual(result.data["checks"][0]["id"], "box-a.runtime.claude.login")
            if level == "fail":
                self.assertEqual(result.error["code"], "requirement_missing")
                self.assertEqual(result.error["details"]["failed"], ["box-a.runtime.claude.login"])

    def test_doctor_command_error_without_report_keeps_cause(self):
        response = self.response("doctor", "box-a", error=errors.refused("schema mismatch", "version_skew"))
        with mock.patch.object(transport, "fanout", return_value={"box-a": response}):
            result = self.dispatch("doctor", "--host", "all")
        self.assertEqual(result.exit_code, 8)
        self.assertEqual(result.error["details"].get("unreachable", []), [])
        self.assertEqual(result.error["details"]["hosts"]["box-a"]["code"], "version_skew")
        self.assertIn("schema mismatch", text.render("doctor", result.data))
        self.assertNotIn("unreachable", text.render("doctor", result.data))

    def test_framework_failed_verdict_is_not_partial(self):
        failed = self.response("framework validate", "box-a", data=self.report().to_json(),
                               error=errors.AirshipError("framework", "validation failed", code="framework_checks_failed"))
        with mock.patch.object(transport, "fanout", return_value={"box-a": failed}):
            result = self.dispatch("framework", "validate", "none", "--host", "all")
        self.assertEqual(result.exit_code, 14)
        self.assertEqual(result.error["code"], "framework_checks_failed")
        self.assertEqual(result.data["verdict"], "fail")
        self.assertEqual(result.data["hosts"]["box-a"], failed.data)
        self.assertEqual(result.data["checks"][0]["id"], "box-a.runtime.claude.login")

    def test_framework_unreachable_host_fails_combined_verdict(self):
        down = self.response("framework validate", "box-a", error=errors.unreachable("offline"))
        with mock.patch.object(transport, "fanout", return_value={"box-a": down}):
            result = self.dispatch("framework", "validate", "none", "--host", "all")
        self.assertEqual(result.exit_code, 8)
        self.assertEqual(result.data["verdict"], "fail")
        self.assertEqual(result.data["hosts"]["box-a"]["error"]["kind"], "unreachable")

    def test_shared_aggregator_keeps_data_from_failed_commands(self):
        for command, field in ((["usage"], "hosts"), (["models", "ls"], "hosts"),
                               (["history", "ls"], "records"), (["decisions", "ls"], "decisions"),
                               (["move", "ls"], "moves"), (["reap"], "reaped"), (["lane", "reap"], "reaped")):
            answered = self.response(" ".join(command), "local", data={field: [{"id": "retained"}]},
                                     error=errors.AirshipError("partial", "incomplete"))
            down = self.response(" ".join(command), "box-a", error=errors.unreachable("offline"))
            with self.subTest(command=command), mock.patch.object(transport, "fanout", return_value={"local": answered, "box-a": down}):
                result = self.dispatch(*command, "--host", "all")
            self.assertEqual(result.exit_code, 8)
            self.assertEqual(result.data[field], [{"id": "retained"}])
            self.assertEqual(result.error["details"]["hosts"]["local"]["kind"], "partial")

    def test_status_and_ls_keep_failed_response_and_reachability(self):
        rows = {"box-a": self.response("status", "box-a", data={"hosts": [
            {"id": "box-a", "reachable": True, "units": [{"id": "box-a:worker", "name": "worker", "host": "box-a", "role": "lane"}],
             "checks": [{"id": "retained"}], "error": errors.not_ready("collection timed out", "timeout").to_json()}]},
            error=errors.AirshipError("partial", "some hosts could not be checked")),
            "box-b": self.response("status", "box-b", error=errors.unreachable("offline"))}
        for command in (["status"], ["ls"], ["lane", "ls"]):
            with self.subTest(command=command), mock.patch.object(transport, "call", side_effect=lambda cfg, host, argv: rows[host]), \
                 mock.patch.object(status, "host_status", return_value={"id": "local", "reachable": True, "units": []}):
                result = self.dispatch(*command, "--host", "all")
            self.assertEqual(result.exit_code, 8)
            if command == ["status"]:
                a, b = result.data["hosts"][1:]
                self.assertTrue(a["reachable"])
                self.assertFalse(b["reachable"])
                self.assertEqual(a["error"]["code"], "timeout")
                self.assertEqual(a["checks"], [{"id": "retained"}])
                rendered = text.render("status", result.data)
                self.assertIn("box-a: failed", rendered)
                self.assertIn("box-b: unreachable", rendered)
                self.assertEqual(util.schema_errors(catalog.load_schema("status"), result.data), [])
            else:
                self.assertEqual(result.data["units"], rows["box-a"].data["hosts"][0]["units"])
        self.assertNotIn("box-a", store.read_json(paths.state_dir() / "status-cache.json", {}))

    def test_status_watch_errors_preserve_actual_reachability(self):
        self.ctx.emit = mock.Mock()
        updates = queue.Queue()
        updates.put(("box-a", {"id": "box-a", "reachable": True,
                              "error": errors.not_ready("collection failed", "timeout").to_json()}))
        with mock.patch.object(util, "sleep", side_effect=KeyboardInterrupt), self.assertRaises(KeyboardInterrupt):
            status._watch_loop(self.ctx, [], 2, updates, {})
        event = self.ctx.emit.call_args.args[0]
        self.assertEqual(event["type"], "host_error")
        output = io.StringIO()
        rendered = text.StatusFrames(out=output, clock=lambda: 0)
        # The text watcher must infer reachability from the actual error kind too.
        rendered(event)
        self.assertIn("box-a: failed", output.getvalue())

    def test_status_command_error_without_data_is_still_a_failure(self):
        self.cfg.raw["hosts"].pop("box-b")
        response = self.response("status", "box-a", error=errors.refused("schema mismatch", "version_skew"))
        for command in (["status"], ["ls"]):
            with self.subTest(command=command), mock.patch.object(transport, "call", return_value=response), \
                 mock.patch.object(status, "host_status", return_value={"id": "local", "reachable": True, "units": []}):
                result = self.dispatch(*command, "--host", "all")
            self.assertEqual(result.exit_code, 8)
            self.assertEqual(result.error["details"]["hosts"]["box-a"]["code"], "version_skew")
            if command == ["status"]:
                self.assertTrue(result.data["hosts"][1]["reachable"])

    def test_host_check_command_error_is_not_unreachable(self):
        response = self.response("doctor", "box-a", error=errors.refused("schema mismatch", "version_skew"))
        with mock.patch.object(transport, "call", return_value=response), mock.patch.object(doctor, "doctor", return_value=Report([])):
            with self.assertRaises(errors.AirshipError) as caught:
                hosts.check(self.ctx, "box-a")
            self.assertEqual(caught.exception.code, "version_skew")
            result = self.dispatch("host", "check", "box-a")
            self.assertEqual(result.error["code"], "version_skew")
            self.assertIn(result.exit_code, catalog.find(("host", "check")).exits)
            result = hosts.check(self.ctx, all_hosts=True)
        row = result["hosts"]["box-a"]
        self.assertIn("schema mismatch", row["checks"][0]["title"])
        self.assertNotIn("unreachable", row["checks"][0]["title"])
