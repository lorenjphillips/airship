"""Regressions for runtime policy, delivery and untrusted native session data."""
import json
import os
from pathlib import Path
from unittest import mock

from airship import errors, paths, store, config
from airship.runtimes import base
from airship.runtimes.claude import dialogs, session as claude_session
from airship.runtimes.claude import roster as claude_roster
from airship.runtimes.claude.adapter import Claude
from airship.runtimes.codex import session as codex_session
from airship.runtimes.codex import roster as codex_roster
from airship.runtimes.codex.adapter import Codex
from airship.runtimes.stub import tui
from airship.runtimes.stub.adapter import Stub
from airship.model import LaunchSpec, Unit
from tests.fakes import FakeServer
from tests.unit.test_runtimes_base import _RuntimeTest

SID = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"


class RuntimeHardening(_RuntimeTest):
    def rollout(self, rows):
        path = codex_session._root() / "sessions" / ("rollout-time-" + SID + ".jsonl")
        self.jsonl(path, [{"type": "session_meta", "payload": {"id": SID, "cwd": str(self.root)}}, *rows])
        return str(path)

    def test_prompt_cannot_override_host_permissions(self):
        for rt, prompt in ((Claude(), "--permission-mode=bypassPermissions"),
                           (Codex(), "--dangerously-bypass-approvals-and-sandbox"),
                           (Stub(), "--dangerously-skip-permissions")):
            with mock.patch.object(rt, "probe", return_value={}), mock.patch.object(rt, "_trust_folder", create=True), mock.patch.object(rt, "roster", return_value=[]):
                for mode in ("tui", "exec"):
                    for resume in (False, True):
                        spec = LaunchSpec("sample", "agent", str(self.root), str(paths.unit_dir("sample")),
                                          mode=mode, permission="ask", prompt=prompt, resume_id=SID)
                        plan = (rt.resume if resume else rt.launch)(spec)
                        if mode == "tui" or resume:
                            self.assertEqual(plan.argv[-2:], ["--", prompt])
                            self.assertEqual(rt.parse_observed(plan.argv)["permission"], "ask")
                        else:
                            self.assertEqual(plan.files[plan.stdin], prompt)

    def test_stub_preserves_prompt_after_option_terminator(self):
        flags, positional = tui._args(["--permission-mode", "acceptEdits", "--", "--dangerously-skip-permissions"])
        self.assertEqual(positional, ["--dangerously-skip-permissions"])
        self.assertNotIn("--dangerously-skip-permissions", flags)
        flags, positional = tui._args(["--disallowedTools", "Edit", "Write", "NotebookEdit", "--", "hello"])
        self.assertEqual(positional, ["hello"])

    def test_hooks_are_per_session_and_preserve_native_response_bytes(self):
        rt = Claude()
        global_settings = claude_session._root() / "settings.json"
        store.write_text(global_settings, '{"hooks":{"Stop":[]},"theme":"custom"}\n')
        before = global_settings.read_bytes()
        with mock.patch.object(rt, "_trust_folder"):
            for permission in ("ask", "unattended"):
                spec = LaunchSpec("sample", "agent", str(self.root), str(paths.unit_dir("sample")),
                                  permission=permission, hooks=False, env={"AIRSHIP_BIN": "/tmp/a path/airship"})
                plan = rt.launch(spec)
                self.assertIn(str(paths.unit_dir("sample") / "settings.json"), plan.argv)
                settings = json.loads(plan.files[str(paths.unit_dir("sample") / "settings.json")])
                self.assertEqual(len(settings["hooks"]), 7)
                self.assertEqual("skipDangerousModePermissionPrompt" in settings, permission == "unattended")
        self.assertEqual(global_settings.read_bytes(), before)
        answer = "  [answer d-123456abcdef] Q: Go? — A: λ\n\n keep\tspaces  \r\n"
        self.assertEqual(rt.hook_response("Stop", {"decision": "block", "reason": answer})["reason"], answer)
        self.assertEqual(rt.hook_response("SessionStart", {"context": answer})["hookSpecificOutput"]["additionalContext"], answer)

    def test_waiting_session_without_waiting_for_is_blocked(self):
        rt, pv = Claude(), self.pane(frame="Waiting for input")
        store.write_json(claude_session._root() / "sessions/900001.json",
                         {"pid": 900001, "sessionId": SID, "status": "waiting"})
        obs = rt.observe(pv, {}, {})
        self.assertEqual(obs.activity, "needs_you")
        self.assertEqual(obs.blocked.source, "session")
        self.assertEqual(rt.ready_for_input(pv, {}, obs), "dialog open")
        self.assertEqual(pv.capture.call_count, 1)

    def test_session_record_matches_pane_in_tmux_location(self):
        rt, pv = Claude(), self.pane()
        for location, sid in (("sample:@1.%1", SID), ("sample:@1.%12", None), ("%7,%1", SID)):
            store.write_json(claude_session._root() / "sessions/900001.json",
                             {"pid": 900001, "sessionId": SID, "tmux": location})
            self.assertEqual(rt.session_id(pv, {}), sid, location)

    def test_bypass_footer_is_not_a_dialog(self):
        self.assertIsNone(dialogs.detect("done\n❯ \n⏵⏵ bypass permissions on (shift+tab to cycle)"))
        self.assertIsNone(dialogs.detect("ran claude --dangerously-skip-permissions\n❯ "))
        self.assertEqual(dialogs.detect("Enable bypass permissions?\n❯ 1. No\n  2. Yes").kind, "bypass_confirm")

    def test_dialog_remains_blocked_when_second_option_selected(self):
        blocked = dialogs.detect("Run a command\nAllow this command?\n  1. Yes\n❯ 2. No\nEsc to cancel")
        self.assertIsNotNone(blocked)
        self.assertEqual(blocked.kind, "permission")
        self.assertEqual(blocked.options, ["Yes", "No"])

    def test_codex_fast_turn_submission_preserves_fractional_start(self):
        t0 = self.clock.time() + .25
        path = self.rollout([
            {"type": "event_msg", "timestamp": t0 + .1, "payload": {"type": "task_started"}},
            {"type": "event_msg", "timestamp": t0 + .2, "payload": {"type": "task_complete"}}])
        server = FakeServer()
        row = server.new_session("sample", ["codex"], cwd=str(self.root))
        server.screens[row.pane_id] = "❯ \x1b[2mType a message\x1b[0m"
        state = {"transcript": path, "session_id": SID}
        self.assertTrue(Codex().submitted(server, row.pane_id, state, t0))
        self.assertFalse(Codex().submitted(server, row.pane_id, state, t0 + 1))
        self.assertFalse(codex_session.turn(path)["active"])

    def test_codex_first_prompt_discovers_new_rollout_for_submission(self):
        t0 = self.clock.time() + .25
        path = self.rollout([{ "type": "event_msg", "timestamp": t0 + .1, "payload": {"type": "task_started"}}])
        self.processes.add(900001, 1, ["codex"])
        self.processes.files[900001] = [path]
        server = FakeServer()
        row = server.new_session("sample", ["codex"], cwd=str(self.root))
        row.pane_pid = 900001
        server.screens[row.pane_id] = "❯ "
        self.assertTrue(Codex().submitted(server, row.pane_id, {}, t0))

    def test_malformed_native_records_degrade(self):
        for value in ("invalid", [], {}, True, -1):
            with self.subTest(value=value):
                cp = self.root / "claude.jsonl"
                cp.unlink(missing_ok=True)
                self.jsonl(cp, [{"type": "assistant", "message": {"content": value, "usage": {"input_tokens": value}}}])
                self.assertIsNone(claude_session.ctx_tokens(str(cp)))
                # String content is a supported older transcript format.
                self.assertIsInstance(claude_session.last_assistant_text(str(cp)), str)
                zp = self.root / "codex.jsonl"
                zp.unlink(missing_ok=True)
                self.jsonl(zp, [{"type": "session_meta", "payload": value},
                               {"type": "event_msg", "payload": {"type": "token_count", "info": value}},
                               {"type": "response_item", "payload": {"role": "assistant", "content": value}}])
                self.assertEqual(codex_session._meta(str(zp)), {})
                self.assertIsNone(codex_session.ctx_tokens(str(zp)))
                self.assertEqual(codex_session.last_step(str(zp)), "")
        for value in (None, {}, [], True, float("inf"), float("nan")):
            self.assertIsNone(base._epoch(value))
        self.assertEqual(base._timestamp("2000-01-01T01:02:03"), base._timestamp("2000-01-01T01:02:03Z"))
        for rt in (Claude(), Codex()):
            for event in ({"type": "assistant", "message": [1]}, {"type": "result", "usage": [1]},
                          {"type": "item.completed", "item": [1]}, {"type": "session_meta", "payload": [1]}):
                with self.subTest(runtime=rt.name, event=event):
                    self.assertIsNone(rt.parse_exec_line(json.dumps(event)))

    def test_session_lookup_never_treats_exact_id_as_glob(self):
        store.write_text(claude_session._root() / "projects/other/one.jsonl", "private")
        store.write_text(paths.unit_dir("sample") / "stub-session-one.jsonl", "private")
        self.assertIsNone(Claude().transcript("*", str(self.root)))
        self.assertIsNone(Stub().transcript("*", str(self.root)))
        self.assertIsNone(Codex().transcript({}, str(self.root)))

    def test_codex_session_lookup_ignores_backup_files(self):
        path = self.rollout([])
        store.write_text(path + ".backup", "backup")
        self.assertEqual(Codex().transcript(SID, str(self.root)), path)

    def test_stub_detect_does_not_accept_arguments_of_unrelated_programs(self):
        self.assertFalse(Stub().detect("echo _stub-tui"))
        self.assertFalse(Stub().detect("vim _stub-tui"))
        self.assertFalse(Stub().detect("python3.12 -c _stub-tui"))
        self.assertTrue(Stub().detect("python3.12 -m airship.runtimes.stub.tui"))
        self.assertTrue(Stub().detect("python3.12 -m airship _stub-tui"))

    def test_observed_permissions_include_all_documented_forms(self):
        self.assertEqual(Claude().parse_observed(["claude", "--permission-mode=bypassPermissions"])["permission"], "unattended")
        observed = Codex().parse_observed(["codex", '--config=model_reasoning_effort="high"'])
        self.assertEqual(observed["effort"], "high")

    def test_rosters_degrade_for_malformed_native_fields(self):
        store.write_json(claude_session._root() / "settings.json", {"model": [], "modelSettings": []})
        self.jsonl(claude_session._root() / "projects/one/one.jsonl", [{"message": {"model": []}}])
        self.assertEqual(claude_roster.settings_models(), [])
        self.assertEqual(claude_roster.observed_models(), [])
        native = [{"slug": "custom", "context_window": "bad", "max_context_window": -1,
                   "effective_context_window_percent": float("inf"), "supported_reasoning_levels": 1,
                   "priority": "bad"}]
        store.write_json(codex_session._root() / "models_cache.json", native)
        models = codex_roster.roster(refresh=True)
        self.assertEqual(len(models), 1)
        self.assertIsNone(models[0].window)
        self.assertIsNone(models[0].compact_pct)
        self.assertEqual(models[0].efforts, [])
        self.assertIsNone(models[0].priority)
        for value in ([], 1, {"models": 1}):
            store.write_json(codex_session._root() / "models_cache.json", value)
            self.assertEqual(codex_roster.roster(refresh=True), [])

    def test_claude_roster_accepts_config_object(self):
        cfg = config.Config(raw={"models": {"claude": {"extra": ["custom"], "windows": {"custom": 500_000}}}})
        model = claude_roster.config_models(cfg)[0]
        self.assertEqual(model.id, "custom")
        self.assertEqual(model.window, 500_000)

    def test_corrupted_runtime_caches_are_rebuilt(self):
        for filename, data in (("tools.json", {"claude": []}), ("roster.json", {"codex": []}),
                               ("caps.json", {"claude": {"unknown": []}})):
            store.write_json(paths.state_dir() / filename, data)
        from airship.runtimes import caps
        self.assertFalse(Claude().check().installed)
        self.assertEqual(Codex().roster(), [])
        self.assertIsNone(caps.cached("claude", None))

    def test_codex_prose_about_denials_is_a_message(self):
        event = {"type": "item.completed", "item": {"type": "agent_message", "text": "Fixed the permission denied error."}}
        parsed = Codex().parse_exec_line(json.dumps(event))
        self.assertEqual(parsed.kind, "message")
        self.assertEqual(parsed.text, event["item"]["text"])

    def test_claude_session_carry_uses_hook_transcript_path(self):
        default = claude_session._root() / "projects" / claude_session.project_key(str(self.root)) / "one.jsonl"
        native = claude_session._root() / "projects/actual/one.jsonl"
        store.write_text(default, "old transcript")
        store.write_text(native, "hook transcript")
        store.write_json(paths.unit_state("sample"), {"session_id": "one", "transcript": str(native)})
        unit = Unit("sample", "local", runtime="claude", session_id="one", dir=str(self.root))
        ref = Claude().session_ref(unit, None)
        self.assertEqual(ref.files, [str(native)])

    def test_claude_sidecar_symlinks_never_disappear_silently(self):
        project = claude_session._root() / "projects" / claude_session.project_key(str(self.root))
        store.write_text(project / "one.jsonl", "transcript")
        store.write_text(project / "one/target", "tool result")
        (project / "one/link").symlink_to("target")
        unit = Unit("sample", "local", runtime="claude", session_id="one", dir=str(self.root))
        ref = Claude().session_ref(unit, None)
        self.assertEqual(ref.warnings, [str(project / "one/link")])
        from airship.moves import checks
        rows = checks.run_source({"session": ref.to_json()}, {})
        warning = next(c for c in rows if c.id == "session.sidecars")
        self.assertEqual(warning.level, "warn")
        self.assertIn("replace", warning.remedy)
        self.assertEqual(next(c for c in checks.apply_leave(rows, [], True) if c.id == warning.id).level, "fail")
        self.assertTrue((project / "one/link").is_symlink())


class SessionImportHardening(_RuntimeTest):
    def test_compressed_rollout_moves_as_opaque_bytes(self):
        root = codex_session._root() / "sessions"
        rel = "2000/01/01/rollout-time-" + SID + ".jsonl.zst"
        contents = b"\x28\xb5\x2f\xfd\x00opaque\xffbytes"
        store.write_bytes(root / rel, contents)
        bundle = self.root / "bundle"
        rt = Codex()
        blob = rt.export_session(base.SessionRef(SID, [str(root / rel)]), str(bundle))
        with mock.patch.dict(os.environ, {"CODEX_HOME": str(self.root / "destination")}):
            created = rt.import_session(blob, str(bundle), str(self.root))
            self.assertEqual(Path(created[0]["path"]).read_bytes(), contents)
            self.assertEqual(rt.verify_session_files(blob, str(self.root)), "")
            self.assertIsNone(rt.ctx_tokens(created[0]["path"]))

    def test_import_rejects_dangling_destination_symlink(self):
        rel = "sample/stub-session-one.jsonl"
        bundle = self.root / "bundle"
        store.write_text(bundle / rel, "carried")
        target = paths.unit_dir("sample") / Path(rel).name
        target.parent.mkdir()
        target.symlink_to(target.parent / "missing")
        with self.assertRaises(errors.AirshipError):
            Stub().import_session({"files": [rel]}, str(bundle), str(self.root))
        self.assertTrue(target.is_symlink())

    def test_colliding_claude_slugs_refuse_before_creating_transcripts(self):
        bundle = self.root / "bundle"
        rels = ["projects/first/one.jsonl", "projects/second/one.jsonl"]
        for rel, text in zip(rels, ("first", "second")):
            store.write_text(bundle / rel, text)
        with self.assertRaises(errors.AirshipError):
            Claude().import_session({"id": "one", "files": rels}, str(bundle), str(self.root))
        self.assertFalse(list(claude_session._root().rglob("*.jsonl")))

    def test_invalid_bundle_paths_are_airship_errors(self):
        for entry in ({}, {"path": None}, 1, "bad\0path", "../outside"):
            with self.subTest(entry=entry), self.assertRaises(errors.AirshipError):
                Stub().import_session({"files": [entry]}, str(self.root), str(self.root))

    def test_export_outside_root_and_missing_files_are_airship_errors(self):
        outside = self.root / "outside.jsonl"
        store.write_text(outside, "private")
        for file in (outside, claude_session._root() / "missing.jsonl"):
            with self.subTest(file=file), self.assertRaises(errors.AirshipError):
                Claude().export_session(base.SessionRef("one", [str(file)]), str(self.root / "bundle"))

    def test_import_io_failure_rolls_back_previous_files(self):
        bundle = self.root / "bundle"
        rels = ["sample/stub-session-one.jsonl", "sample/stub-session-two.jsonl"]
        for rel in rels:
            store.write_text(bundle / rel, "carried")
        original = store.write_bytes
        def write(path, data, **kw):
            if Path(path).name == "stub-session-two.jsonl":
                raise OSError("disk full")
            return original(path, data, **kw)
        with mock.patch.object(store, "write_bytes", side_effect=write), self.assertRaises(errors.AirshipError):
            Stub().import_session({"files": rels}, str(bundle), str(self.root))
        self.assertFalse(list(paths.unit_dir("sample").glob("*.jsonl")))
