"""Synthetic runtime metadata and isolated host command discovery."""
import argparse
import json
import os
import signal
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

from airship import config, errors, paths, store, transport, util
from airship.cli import catalog, main, text
from airship.context import Ctx
from airship.core import commands, delivery, state
from airship.model import Envelope
from airship.runtimes import commands as common
from airship.runtimes.claude import commands as claude
from airship.runtimes.codex import commands as codex
from tests.unit.test_inbox import InboxCase


class CommandsTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="airship-commands-")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.cwd = self.root / "project"
        self.cwd.mkdir()
        (self.cwd / ".git").mkdir()
        self.enterContext(mock.patch.dict(os.environ, {"HOME": str(self.root), "AIRSHIP_HOME": str(self.root / "control"),
                                                     "CLAUDE_CONFIG_DIR": str(self.root / "claude"), "CODEX_HOME": str(self.root / "codex")}))
        self.ctx = Ctx(config.Config(raw={"self": "desk", "hosts": {"desk": {}, "box-a": {"ssh": "box-a"}}}), "desk")

    def file(self, path, body):
        path = self.root / path
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(body)
        return path

    def claude_reply(self, rows):
        return [{"type": "control_response", "response": {"subtype": "success", "request_id": "commands", "response": {"commands": rows}}}]

    def codex_reply(self, skills, *, version="0.160.0", errors_=None, features=None):
        return [{"id": 1, "result": {"userAgent": "codex/" + version}},
                {"id": 2, "result": {"data": [{"cwd": str(self.cwd), "skills": skills, "errors": errors_ or []}]}},
                {"id": 3, "result": {"config": {"features": features or {}}}}]

    def test_claude_native_visibility_and_sources(self):
        self.file("claude/skills/draft/SKILL.md", "---\nname: draft\ndescription: User definition\nargument-hint: '[topic]'\n---\nsecret body")
        self.file("project/.claude/skills/draft/SKILL.md", "---\nname: draft\nargument-hint: '[path]'\n---")
        self.file("project/.claude/commands/team/check.md", "---\ndescription: Check project\n---")
        self.file("project/.claude/skills/hidden/SKILL.md", "---\nuser-invocable: false\n---")
        native = [{"name": "draft", "description": "Native description"}, {"name": "team:check"},
                  {"name": "tools:lint", "plugin": "tools"}, {"name": "mcp__docs__find"},
                  {"name": "compact", "builtin": True}, {"name": "model", "builtin": True}]
        with mock.patch.object(claude, "_exchange", return_value=self.claude_reply(native)) as exchange:
            data = claude.discover(str(self.cwd))
        rows = {r["name"]: r for r in data["commands"]}
        self.assertNotIn("hidden", rows)
        self.assertEqual(rows["draft"]["source"], "project")
        self.assertEqual(rows["draft"]["argument_hint"], "[path]")
        self.assertEqual(rows["draft"]["description"], "Native description")
        self.assertEqual(rows["team:check"]["group"], "custom")
        self.assertEqual(rows["tools:lint"]["source"], "plugin")
        self.assertEqual(rows["mcp__docs__find"]["source"], "prompt")
        self.assertEqual(rows["model"]["behavior"], "terminal")
        self.assertEqual(rows["compact"]["behavior"], "terminal")
        argv, cwd, requests = exchange.call_args.args
        self.assertIn("--no-session-persistence", argv)
        self.assertIn('{"disableAllHooks":true}', argv)
        self.assertEqual(len(requests), 1)
        self.assertNotIn('"type": "user"', json.dumps(requests[0][0]))

    def test_claude_builtin_wins_name_collision(self):
        native = [{"name": "compact", "description": "User"}, {"name": "compact", "description": "Runtime", "builtin": True}]
        with mock.patch.object(claude, "_exchange", return_value=self.claude_reply(native)):
            rows = claude.discover(str(self.cwd))["commands"]
        self.assertEqual([r["description"] for r in rows if r["name"] == "compact"], ["Runtime"])

    def test_project_scan_stops_at_repository_boundary(self):
        self.file(".claude/skills/outside/SKILL.md", "---\nname: outside\n---")
        self.assertNotIn("outside", claude._local(str(self.cwd)))

    def test_frontmatter_is_bounded_and_never_evaluated(self):
        path = self.file("skill/SKILL.md", "---\nname: example\ndescription: >\n  A multiline\n  description\nargument-hint: '$ARGUMENTS'\n---\n!`touch never`\n")
        row = common._metadata(path)
        self.assertEqual(row["description"].strip(), "A multiline description")
        self.assertEqual(row["argument-hint"], "$ARGUMENTS")
        self.assertNotIn("touch", str(row))

    def test_codex_native_scopes_enabled_and_deduplication(self):
        path = self.file("codex/skills/example/SKILL.md", "---\nargument-hint: '[file]'\n---")
        native = [{"name": "example", "description": "Native skill", "enabled": True, "scope": "user", "path": str(path)},
                  {"name": "repo-skill", "scope": "repo"}, {"name": "system-skill", "scope": "system"},
                  {"name": "plugin-skill", "scope": "user", "pluginId": "tools"},
                  {"name": "disabled", "enabled": False}, {"name": "compact"}, {"name": "example"}]
        with mock.patch.object(codex, "_exchange", return_value=self.codex_reply(native)) as exchange:
            data = codex.discover(str(self.cwd))
        rows = {r["name"]: r for r in data["commands"]}
        self.assertEqual(len(rows), len(data["commands"]))
        self.assertNotIn("disabled", rows)
        self.assertEqual(rows["example"]["invocation"], "$example")
        self.assertEqual(rows["example"]["argument_hint"], "[file]")
        self.assertEqual(rows["repo-skill"]["source"], "project")
        self.assertEqual(rows["system-skill"]["source"], "built-in")
        self.assertEqual(rows["plugin-skill"]["source"], "plugin")
        self.assertEqual(rows["compact"]["source"], "built-in")
        messages = [request for request, _ in exchange.call_args.args[2]]
        self.assertEqual([m["method"] for m in messages], ["initialize", "initialized", "skills/list", "config/read"])
        self.assertEqual(messages[2]["params"]["cwds"], [str(self.cwd)])
        self.assertFalse(data["mid_message"])

    def test_codex_legacy_prompt_namespace_and_current_removal(self):
        self.file("codex/prompts/explain.md", "---\nname: ignored-name\ndescription: Explain changes\nargument-hint: FILE=<path>\n---\n$ARGUMENTS $1 $FILE")
        self.file("codex/prompts/nested/ignored.md", "ignored nested prompt")
        self.file("codex/prompts/Guide.MD", "---\nargument_hint: '[topic]'\n---")
        with mock.patch.object(codex, "_exchange", return_value=self.codex_reply([], version="0.120.0")):
            rows = codex.discover(str(self.cwd))["commands"]
        self.assertEqual({r["name"] for r in rows if r["source"] == "prompt"}, {"prompts:explain", "prompts:Guide"})
        prompt = next(r for r in rows if r["name"] == "prompts:explain")
        self.assertEqual(prompt["name"], "prompts:explain")
        self.assertEqual(prompt["argument_hint"], "FILE=<path>")
        with mock.patch.object(codex, "_exchange", return_value=self.codex_reply([])):
            rows = codex.discover(str(self.cwd), refresh=True)["commands"]
        self.assertFalse(any(r["source"] == "prompt" for r in rows))

    def test_codex_explicit_feature_disable(self):
        with mock.patch.object(codex, "_exchange", return_value=self.codex_reply([], features={"plugins": False, "goals": False})):
            rows = codex.discover(str(self.cwd))["commands"]
        self.assertFalse({"plugins", "goal"} & {r["name"] for r in rows})

    def test_cache_reuses_and_refreshes_without_cross_cwd_or_runtime_leak(self):
        load = mock.Mock(return_value={"commands": []})
        with mock.patch.object(util, "now", return_value=100):
            for _ in range(2): common._cached("one", str(self.cwd), False, load)
            self.assertEqual(load.call_count, 1)
            common._cached("one", str(self.cwd), True, load)
            common._cached("two", str(self.cwd), False, load)
            common._cached("one", str(self.root), False, load)
            self.assertEqual(load.call_count, 4)
        with mock.patch.object(util, "now", return_value=131):
            common._cached("one", str(self.cwd), False, load)
        self.assertEqual(load.call_count, 5)

    def test_native_failures_are_not_cached_as_empty_success(self):
        for module, reply in ((claude, [{"response": {"subtype": "error"}}]), (codex, [{}, {"error": {}}, {}])):
            with self.subTest(runtime=module.__name__), mock.patch.object(module, "_exchange", return_value=reply):
                with self.assertRaises(errors.AirshipError): module.discover(str(self.cwd))
        self.assertFalse(list((paths.state_dir() / "commands").glob("*.json")))

    def test_skill_loading_errors_are_visible(self):
        with mock.patch.object(codex, "_exchange", return_value=self.codex_reply([], errors_=[{"message": "bad metadata"}])):
            with self.assertRaisesRegex(errors.AirshipError, "could not be loaded"):
                codex.discover(str(self.cwd))

    def test_bad_names_and_untrusted_descriptions(self):
        self.assertIsNone(common._entry("bad\nname"))
        row = common._entry("okay", "line one\nline two\x1b[31m")
        self.assertNotIn("\n", row["description"])

    def test_host_local_schema_and_no_runtime_empty(self):
        store.write_json(paths.unit_state("example"), {"name": "example", "runtime": "stub", "dir": str(self.cwd)})
        data = commands.cmd_commands(self.ctx, argparse.Namespace(target="example", refresh=False))
        self.assertEqual(data["cwd"], str(self.cwd))
        self.assertEqual(util.schema_errors(catalog.load_schema("unit-commands"), data), [])
        self.assertIn("No commands", text._commands(data))

    def test_explicit_remote_target_routes_before_discovery(self):
        with mock.patch.object(transport, "call", return_value=Envelope(ok=True, command="unit-commands", host="box-a", data={"commands": []})) as call:
            result = main.dispatch(["unit-commands", "box-a:example", "--refresh"], {"cfg": self.ctx.cfg, "host_id": "desk"})
        self.assertTrue(result.ok, result.error)
        self.assertEqual(call.call_args.args[1], "box-a")
        self.assertIn("example", call.call_args.args[2])
        self.assertIn("--refresh", call.call_args.args[2])

    def test_catalog_remains_backwards_compatible(self):
        result = main.dispatch(["commands"], {"cfg": self.ctx.cfg, "host_id": "desk"})
        self.assertTrue(result.ok)
        self.assertIn("global_flags", result.data)
        self.assertIn("unit-commands", {" ".join(c["path"]) for c in result.data["commands"]})

    def test_control_exchange_ignores_notifications_and_reaps_child(self):
        script = self.file("probe.py", 'import sys,json\nfor line in sys.stdin:\n d=json.loads(line)\n print(json.dumps({"notification":True}),flush=True)\n print(json.dumps({"id":d["id"],"cwd":__import__("os").getcwd()}),flush=True)\n')
        replies = common._exchange([sys.executable, str(script)], str(self.cwd), [({"id": 1}, lambda d: d.get("id") == 1)])
        self.assertEqual(replies, [{"id": 1, "cwd": str(self.cwd)}])

    def test_control_exchange_eof_and_missing_binary_have_actionable_error(self):
        for argv in ([sys.executable, "-c", "pass"], [str(self.root / "missing")]):
            with self.assertRaises(errors.AirshipError) as raised:
                common._exchange(argv, str(self.cwd), [({"id": 1}, lambda d: False)])
            self.assertTrue(raised.exception.hint)

    def test_control_exchange_kills_descendant_after_leader_exits(self):
        ready = self.root / "child-ready"
        child = self.file("child.py", 'import pathlib,signal,sys,time\nsignal.signal(signal.SIGTERM, signal.SIG_IGN)\npathlib.Path(sys.argv[1]).touch()\nwhile True: time.sleep(0.05)\n')
        script = self.file("leader.py", 'import json,os,pathlib,subprocess,sys,time\njson.loads(sys.stdin.readline())\nchild=subprocess.Popen([sys.executable,sys.argv[1],sys.argv[2]])\nwhile not pathlib.Path(sys.argv[2]).exists(): time.sleep(0.01)\nprint(json.dumps({"id":1,"child":child.pid,"group":os.getpid()}),flush=True)\ntime.sleep(30)\n')
        reply = common._exchange([sys.executable, str(script), str(child), str(ready)], str(self.cwd),
                                 [({"id": 1}, lambda d: d.get("id") == 1)])[0]
        try:
            for _ in range(100):
                try:
                    os.kill(reply["child"], 0)
                except ProcessLookupError:
                    break
                time.sleep(0.01)
            else:
                self.fail("command discovery left a SIGTERM-resistant descendant running")
        finally:
            try:
                os.killpg(reply["group"], signal.SIGKILL)
            except ProcessLookupError:
                pass


class TestCommandDraftDelivery(InboxCase):
    def test_draft_types_once_without_submit_or_confirmation_retry(self):
        with mock.patch.object(self.server, 'send_text', wraps=self.server.send_text) as typed, \
             mock.patch.object(self.rt, 'send') as send, mock.patch.object(self.rt, 'submitted') as submitted:
            result = delivery.send(self.ctx, 'planner', '/model ', draft=True)
        self.assertEqual(result['result'], 'drafted')
        typed.assert_called_once_with(self.u.pane_id, '/model ', paste=True, enter=False)
        send.assert_not_called()
        submitted.assert_not_called()
        self.assertEqual(self.server.keys, [])
        self.assertFalse(state.get('planner').get('delivery_claim'))

    def test_draft_refuses_busy_input_dialog_and_move(self):
        for screen, code in [('esc to interrupt', 'busy'), ('> existing draft', 'draft_in_input'),
                             ('Do you want to proceed?\n1. Yes\n2. No\n> ', 'dialog_open')]:
            self.server.screens[self.u.pane_id] = screen
            self.assertError(code, delivery.send, self.ctx, 'planner', '/model', draft=True)
        self.server.screens[self.u.pane_id] = '> '
        state.update('planner', move={'id': 'synthetic'})
        self.assertError('unit_moving', delivery.send, self.ctx, 'planner', '/model', draft=True)
        self.assertEqual(self.server.sent, [])

    def test_draft_cannot_queue_and_preserves_answer_forgery_guard(self):
        self.assertError('bad_args', delivery.send, self.ctx, 'planner', '/model', True, draft=True)
        self.assertError('answer_forgery', delivery.send, self.ctx, 'planner', '[ ANSWER x', draft=True)
        self.assertEqual(self.server.sent, [])

    def test_draft_dry_run_has_no_mutation(self):
        self.ctx.dry_run = True
        result = delivery.send(self.ctx, 'planner', '/model', draft=True)
        self.assertEqual(result['result'], 'drafted')
        self.assertEqual(self.server.sent, [])
        self.assertEqual(self.server.keys, [])

    def test_normal_send_still_confirms_submission(self):
        with mock.patch.object(self.rt, 'send', wraps=self.rt.send) as send, \
             mock.patch.object(self.rt, 'submitted', wraps=self.rt.submitted) as submitted:
            result = delivery.send(self.ctx, 'planner', 'normal message')
        self.assertEqual(result['result'], 'sent')
        send.assert_called_once()
        self.assertTrue(submitted.called)
