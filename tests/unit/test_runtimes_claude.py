import json
import os
import re
import shlex
from pathlib import Path
from unittest import mock

from airship import errors, paths, store, util
from airship.model import Blocked, LaunchSpec, Unit
from airship.runtimes import caps
from airship.runtimes.base import SessionRef, Unsupported
from airship.runtimes.claude import dialogs, roster, session
from airship.runtimes.claude.adapter import Claude
from tests.fakes import FakeServer
from tests.unit.test_runtimes_base import _RuntimeTest


class TestClaude(_RuntimeTest):
    def setUp(self):
        super().setUp()
        self.rt = Claude()
        self.enterContext(mock.patch.object(Claude, "probe", return_value={"permission_modes": True, "permission_prompts": True}))
        self.enterContext(mock.patch.object(Claude, "efforts", return_value=["low", "medium", "high"]))

    def spec(self, **kwargs):
        return LaunchSpec("sample", "agent", str(self.root), str(paths.unit_dir("sample")), **kwargs)

    def test_argv_matrix(self):
        for mode in ("tui", "exec"):
            for resume in (False, True):
                for permission in ("ask", "auto", "unattended"):
                    with self.subTest(mode=mode, resume=resume, permission=permission):
                        spec = self.spec(mode=mode, permission=permission, resume_id="session-one" if resume else None, session_id="session-one")
                        plan = (self.rt.resume if resume else self.rt.launch)(spec)
                        self.assertEqual(plan.argv[0], "claude")
                        self.assertEqual("--dangerously-skip-permissions" in plan.argv, permission == "unattended")
                        self.assertNotIn("--model", plan.argv)
                        self.assertNotIn("--effort", plan.argv)
                        self.assertNotIn("--continue", plan.argv)
                        self.assertIn("--resume" if resume else "--session-id", plan.argv)
                        settings = json.loads(plan.files[str(paths.unit_dir("sample") / "settings.json")])
                        self.assertEqual("skipDangerousModePermissionPrompt" in settings, permission == "unattended")
                        self.assertEqual(plan.stdin, "/dev/null" if mode == "exec" and resume else str(paths.unit_dir("sample") / "prompt.md") if mode == "exec" else None)

    def test_brief_skills_and_allowlist(self):
        plan = self.rt.launch(self.spec(mode="exec", brief="Keep quotes ' and Unicode λ", model="custom-model", effort="high", prompt="multi\nline", skills_dir="/tmp/plugin", extra_dirs=["/tmp/common"], allow=["git status"]))
        self.assertIn("--append-system-prompt-file", plan.argv)
        self.assertIn("--plugin-dir", plan.argv)
        self.assertIn("Bash(git status:*)", plan.argv)
        self.assertIn("Read", plan.argv)
        self.assertEqual(plan.files[plan.stdin], "multi\nline")
        self.assertIn("custom-model", plan.argv)
        self.assertIn("high", plan.argv)

    def test_invalid_effort_and_resume(self):
        with self.assertRaises(errors.AirshipError) as cm:
            self.rt.launch(self.spec(effort="other"))
        self.assertEqual(cm.exception.code, "invalid_effort")
        with self.assertRaises(errors.AirshipError):
            self.rt.resume(self.spec())

    def test_auto_capabilities(self):
        with mock.patch.object(self.rt, "probe", return_value={}):
            with self.assertRaises(Unsupported):
                self.rt.permission_argv("auto", "tui")
        with mock.patch.object(self.rt, "probe", return_value={"permission_modes": True}):
            with self.assertRaises(Unsupported):
                self.rt.permission_argv("auto", "exec")

    def test_observed_roundtrip(self):
        for mode in ("tui", "exec"):
            for permission in ("ask", "auto", "unattended"):
                argv = ["claude", "--model=test-model", "--effort", "high", *self.rt.permission_argv(permission, mode)]
                self.assertEqual(self.rt.parse_observed(argv), {"model": "test-model", "effort": "high", "permission": permission})

    def test_detect_only_binary_or_node_wrapper(self):
        for args in ("claude --resume one", "/opt/bin/claude", "node /opt/lib/claude.js --resume one", "sh -c claude"):
            self.assertTrue(self.rt.detect(args))
        for args in ("sh -c 'echo claude'", "echo claude", "vim /tmp/claude", "'broken"):
            self.assertFalse(self.rt.detect(args))

    def test_slug_realpath_and_fallback(self):
        work = self.root / "real-dir"
        work.mkdir()
        link = self.root / "alias"
        link.symlink_to(work, target_is_directory=True)
        self.assertEqual(session.project_key(str(link)), session.project_key(str(work)))
        self.assertEqual(session.project_key(str(link)), re.sub(r"[^A-Za-z0-9]", "-", str(work.resolve())))
        p = session._root() / "projects" / "other" / "one.jsonl"
        store.write_text(p, "")
        self.assertEqual(session.transcript("one", str(link)), str(p))
        self.assertIsNone(session.transcript("../one", str(link)))

    def test_record_pid_and_pane_must_match(self):
        pv = self.pane()
        p = session._root() / "sessions" / "900001.json"
        store.write_json(p, {"pid": 123, "sessionId": "wrong"})
        self.assertIsNone(self.rt.session_id(pv, {}))
        store.write_json(p, {"pid": 900001, "sessionId": "one", "tmux": {"pane": "%2"}})
        self.assertIsNone(self.rt.session_id(pv, {}))
        store.write_json(p, {"pid": 900001, "sessionId": "one", "tmux": {"pane": "%1"}})
        self.assertEqual(self.rt.session_id(pv, {}), "one")

    def test_tokens_and_last_message_skip_sidechain_and_torn_json(self):
        p = self.root / "transcript.jsonl"
        main = {"type": "assistant", "message": {"usage": {"input_tokens": 10, "cache_read_input_tokens": 20, "cache_creation_input_tokens": 30}, "content": [{"type": "text", "text": "Done. Proceed?"}]}}
        self.jsonl(p, [{"type": "user"}, main, {**main, "isSidechain": True, "message": {"usage": {"input_tokens": 999}}}])
        with p.open("a") as f:
            f.write('{"torn')
        self.assertEqual(session.ctx_tokens(str(p)), 60)
        self.assertEqual(session.last_assistant_text(str(p)), "Done. Proceed?")
        self.assertIsNone(session.ctx_tokens(str(self.root / "missing")))
        self.assertIsNone(session.ctx_tokens(None))

    def test_trust_is_reversible_idempotent_and_preserves_user_keys(self):
        file = session._root().with_suffix(".json")
        store.write_json(file, {"theme": "dark", "projects": {"elsewhere": {"custom": True}}})
        entry = session.trust_folder(str(self.root))
        self.assertEqual(entry["previous"], None)
        self.assertEqual(session.trust_folder(str(self.root)), {})
        data = store.read_json(file)
        self.assertEqual(data["theme"], "dark")
        self.assertTrue(data["projects"][str(self.root.resolve())]["hasTrustDialogAccepted"])
        self.assertEqual(store.read_json(paths.install_file())["outside"], [entry])
        store.write_text(file, "broken json")
        self.assertEqual(session.trust_folder(str(self.root / "new")), {})
        self.assertEqual(file.read_text(), "broken json")

    def test_hooks_and_native_responses(self):
        settings = self.rt.hook_settings(self.spec(permission="ask"), ["/tmp/space path/airship", "hook", "claude"])
        self.assertEqual(len(settings["hooks"]), 7)
        command = settings["hooks"]["SessionStart"][0]["hooks"][0]["command"]
        self.assertEqual(shlex.split(command), ["/tmp/space path/airship", "hook", "claude", "SessionStart"])
        for native, normalized in (("SessionStart", "session_start"), ("Stop", "stop"), ("StopFailure", "stop_failure"), ("UserPromptSubmit", "prompt_submit"), ("Notification", "notification"), ("PreCompact", "pre_compact"), ("SessionEnd", "session_end")):
            event, data = self.rt.normalize_hook(native, {"session_id": "one", "transcript_path": "/tmp/example", "last_assistant_message": "hello", "notification_type": "idle_prompt"})
            self.assertEqual(event, normalized)
            self.assertEqual(data["transcript"], "/tmp/example")
            self.assertEqual(data["last_message"], "hello")
        self.assertEqual(self.rt.hook_response("SessionStart", {"additionalContext": "text"}), {"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": "text"}})
        self.assertEqual(self.rt.hook_response("Stop", {"decision": "block", "reason": "reason"}), {"decision": "block", "reason": "reason"})
        self.assertIsNone(self.rt.hook_response("Stop", None))

    def test_observation_priority_and_one_capture(self):
        pv = self.pane(frame="❯ \x1b[2mTry a task\x1b[0m")
        obs = self.rt.observe(pv, {"state": "idle", "last_message": "Continue?"}, {})
        self.assertEqual(obs.activity, "asked")
        self.assertEqual(self.rt.ready_for_input(pv, {}, obs), "")
        self.assertEqual(pv.capture.call_count, 1)
        pv = self.pane(frame="Allow?\n❯ 1. Yes\n2. No\nEsc to cancel\nesc to interrupt")
        obs = self.rt.observe(pv, {"state": "working"}, {})
        self.assertEqual(obs.activity, "needs_you")
        self.assertEqual(self.rt.ready_for_input(pv, {}, obs), "dialog open")
        self.assertEqual(pv.capture.call_count, 1)

    def test_gate_order(self):
        pv = self.pane(frame="❯ draft")
        obs = self.rt.observe(pv, {"state": "working"}, {})
        self.assertEqual(self.rt.ready_for_input(pv, {}, obs), "busy")
        self.assertEqual(self.rt.ready_for_input(pv, {"move": {"id": "one"}}, obs), "moving")
        self.assertEqual(self.rt.ready_for_input(pv, {"phase": "handoff"}, obs), "refreshing")
        pv.row.pane_dead = True
        self.assertEqual(self.rt.ready_for_input(pv, {"move": "one"}, obs), "not running")
        pv = self.pane(frame="❯ draft")
        obs = self.rt.observe(pv, {"state": "idle"}, {})
        self.assertEqual(self.rt.ready_for_input(pv, {}, obs), "draft in input")
        self.assertEqual(self.rt.idle_reason(obs, pv), "")
        pv.procs = []
        self.assertEqual(self.rt.ready_for_input(pv, {}, obs), "not running")

    def test_waiting_idle_prompt_is_ready(self):
        pv = self.pane()
        obs = self.rt.observe(pv, {"state": "waiting", "notify_type": "idle_prompt"}, {})
        self.assertEqual(self.rt.ready_for_input(pv, {}, obs), "")
        obs = self.rt.observe(pv, {"state": "waiting", "notify_type": "permission_prompt"}, {})
        self.assertEqual(obs.activity, "idle", "Live composer clears stale hook state")
        pv = self.pane(frame="Waiting for input")
        obs = self.rt.observe(pv, {"state": "waiting", "notify_type": "permission_prompt"}, {})
        self.assertEqual(obs.activity, "needs_you")

    def test_exec_events(self):
        cases = [({"type": "system", "subtype": "init", "session_id": "one"}, "session"),
                 ({"type": "assistant", "message": {"content": [{"type": "text", "text": "hello"}]}}, "message"),
                 ({"type": "assistant", "message": {"content": [{"type": "tool_use"}]}}, "tool"),
                 ({"type": "result", "permission_denials": [{"tool": "Bash"}]}, "denied"),
                 ({"type": "result", "result": "done", "usage": {"input_tokens": 20}}, "done"),
                 ({"type": "result", "is_error": True}, "error")]
        for event, kind in cases:
            self.assertEqual(self.rt.parse_exec_line(json.dumps(event)).kind, kind)
        for line in ("not json", "[]", "{}"):
            self.assertIsNone(self.rt.parse_exec_line(line))

    def test_move_export_import_and_conflict(self):
        sid = "session-one"
        source = session._root() / "projects" / session.project_key(str(self.root))
        self.jsonl(source / (sid + ".jsonl"), [{"type": "assistant", "message": {"content": [{"type": "text", "text": "Next step"}]}}])
        store.write_text(source / sid / "subagents" / "child.jsonl", "child bytes")
        store.write_json(session._root() / "todos" / (sid + "-one.json"), {"task": "one"})
        store.write_text(session._root() / "file-history" / sid / "one", "old file")
        unit = Unit("sample", "local", runtime="claude", session_id=sid, dir=str(self.root))
        ref = self.rt.session_ref(unit, None)
        self.assertEqual(len(ref.files), 4)
        self.assertEqual(self.rt.session_quiescent(ref), "")
        bundle = self.root / "bundle"
        blob = self.rt.export_session(ref, str(bundle))
        destroot = self.root / "destination-config"
        with mock.patch.dict(os.environ, {"CLAUDE_CONFIG_DIR": str(destroot)}):
            created = self.rt.import_session(blob, str(bundle), str(self.root / "destination"))
            self.assertEqual(len([item for item in created if item["kind"] == "file"]), 4)
            self.assertEqual(created[-1]["record"]["kind"], "claude_trust")
            self.assertEqual(self.rt.verify_session_files(blob, str(self.root / "destination")), "")
            self.assertEqual(self.rt.last_step(self.rt.transcript(sid, str(self.root / "destination"))), "Next step")
            self.assertEqual(self.rt.import_session(blob, str(bundle), str(self.root / "destination")), [])
            store.write_text(created[0]["path"], "conflicting contents")
            with self.assertRaises(errors.AirshipError):
                self.rt.import_session(blob, str(bundle), str(self.root / "destination"))
        self.assertEqual(self.rt.carry_strategy(ref, {})[0], "resume")
        self.assertEqual(self.rt.carry_strategy(SessionRef(None), {})[0], "fresh")
        self.processes.add(999999, 1, "writer")
        ref.open_by = [999999]
        self.assertTrue(self.rt.session_quiescent(ref))
        self.processes.procs.pop(999999)
        self.assertEqual(self.rt.session_quiescent(ref), "")

    def test_import_rejects_traversal(self):
        with self.assertRaises(errors.AirshipError):
            self.rt.import_session({"id": "one", "files": ["../../outside"]}, str(self.root), str(self.root))

    def test_send_byte_exact_confirmation_and_failure(self):
        server = FakeServer()
        row = server.new_session("sample", ["claude"], cwd=str(self.root), tags={"unit": "sample"})
        text = "  leading\n\ntext ' quotes\ntrailing  "
        with mock.patch.object(self.rt, "submitted", side_effect=[False] * 5 + [True]):
            self.rt.send(server, row.pane_id, text)
        self.assertEqual(server.sent, [(row.pane_id, text)])
        self.assertEqual(len(server.keys), 1)
        with mock.patch.object(self.rt, "submitted", return_value=False):
            with self.assertRaises(errors.AirshipError) as cm:
                self.rt.send(server, row.pane_id, text)
        self.assertEqual(cm.exception.code, "not_submitted")

    def test_missing_submit_hook_never_confirms_a_following_dialog(self):
        server = FakeServer()
        row = server.new_session('sample', ['claude'], cwd=str(self.root), tags={'unit': 'sample'})
        send_key = server.send_key
        def accepted(pane, key):
            send_key(pane, key)
            server.screens[pane] = 'Do you want to proceed?\n❯ 1. Yes\n2. No\nEnter to confirm'
        with mock.patch.object(server, 'send_key', side_effect=accepted), \
             mock.patch.object(self.rt, 'submitted', return_value=False):
            with self.assertRaises(errors.AirshipError) as caught:
                self.rt.send(server, row.pane_id, 'begin')
        self.assertEqual(caught.exception.code, 'not_submitted')
        self.assertEqual(server.keys, [(row.pane_id, ('Enter',))])

    def test_submit_requires_new_hook(self):
        server = FakeServer()
        row = server.new_session("sample", ["claude"], cwd=str(self.root), tags={"unit": "sample"})
        store.write_json(paths.unit_state("sample"), {"submitted_at": self.clock.time() - 1})
        self.assertFalse(self.rt.submitted(server, row.pane_id, {}, self.clock.time()))
        store.write_json(paths.unit_state("sample"), {"submitted_at": self.clock.time() + 0.1})
        self.assertTrue(self.rt.submitted(server, row.pane_id, {}, self.clock.time()))


class TestClaudeRoster(_RuntimeTest):
    def test_merge_and_cache(self):
        store.write_json(session._root() / "settings.json", {"model": "custom-a", "modelSettings": {"custom-b": {}}})
        self.jsonl(session._root() / "projects" / "project" / "one.jsonl", [{"message": {"model": "custom-a"}}])
        self.runner.return_value = util.Proc(0, '--model <model> Example aliases "custom-a" or "custom-c"\n', "")
        cfg = {"models": {"claude": {"extra": ["custom-d"], "windows": {"custom-a": 900_000}}}}
        models = roster.roster(cfg, refresh=True)
        one = next(m for m in models if m.id == "custom-a")
        self.assertEqual(one.sources, ["alias", "settings", "observed", "config"])
        self.assertEqual(one.window, 900_000)
        self.assertEqual(one.window_source, "config")
        self.assertEqual({m.id for m in models}, {"custom-a", "custom-b", "custom-c", "custom-d"})
        self.runner.reset_mock()
        self.assertEqual(len(roster.roster(cfg)), 4)
        self.runner.assert_not_called()

    def test_capability_cache_is_version_scoped(self):
        flags = caps.probe("claude", "1", "--permission-mode (acceptEdits, auto)\n--permission-prompts\n--effort (low, high)")
        self.assertTrue(flags["permission_modes"])
        caps.store("claude", "1", flags)
        self.assertEqual(caps.cached("claude", "1"), flags)
        self.assertIsNone(caps.cached("claude", "2"))

    def test_tool_check_native_login_cache_and_version(self):
        rt = Claude()
        self.runner.side_effect = lambda argv, **kwargs: util.Proc(0, "2.9.0 (runtime)" if "--version" in argv else '{"loggedIn":true}', "")
        with mock.patch("shutil.which", return_value="/tmp/fake-bin/claude"), mock.patch("airship.host.tmux.Server.running", return_value=False):
            checked = rt.check(fresh=True)
            self.assertTrue(checked.installed)
            self.assertTrue(checked.logged_in)
            self.assertEqual(checked.version, "2.9.0")
            self.runner.reset_mock()
            self.assertEqual(rt.check().version, "2.9.0")
            self.runner.assert_not_called()
        with mock.patch("shutil.which", return_value=None):
            checked = rt.check(fresh=True)
            self.assertFalse(checked.installed)
            self.assertEqual(checked.remedy, "install claude")

    def test_effort_help_parser(self):
        self.runner.return_value = util.Proc(0, "--effort <level> (choices: low, medium, high, max)\n", "")
        self.assertEqual(Claude().efforts(None), ["low", "medium", "high", "max"])

    def test_tail_reader_and_roster_degrade_for_unreadable_records(self):
        p = self.root / "malformed.jsonl"
        self.jsonl(p, [{"type": "assistant", "message": "invalid"}, {"type": "assistant", "message": {}}, {"payload": []}, ["invalid"]])
        self.assertIsNone(session.ctx_tokens(str(p)))
        self.assertEqual(session.last_assistant_text(str(p)), "")
        self.assertEqual(session.ctx_tokens(str(self.root)), None)
