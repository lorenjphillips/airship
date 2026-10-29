import json
import os
from pathlib import Path
from unittest import mock

from airship import errors, paths, store, util
from airship.model import LaunchSpec, Unit
from airship.runtimes import caps
from airship.runtimes.base import ModelInfo, SessionRef, Unsupported
from airship.runtimes.codex import roster, session
from airship.runtimes.codex.adapter import Codex, size_window, _window
from tests.fakes import FakeServer
from tests.unit.test_runtimes_base import _RuntimeTest

SID = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
CHILD = "bbbbbbbb-cccc-dddd-eeee-ffffffffffff"


class TestCodex(_RuntimeTest):
    def setUp(self):
        super().setUp()
        self.rt = Codex()
        self.enterContext(mock.patch.object(Codex, "probe", return_value={"approve_for_me": True, "trust_override": True}))
        self.enterContext(mock.patch.object(Codex, "roster", return_value=[ModelInfo("custom-model", "Custom", 272_000, 1_000_000, 0.95, ["low", "high"], sources=["roster"]) ]))

    def spec(self, **kwargs):
        return LaunchSpec("sample", "agent", str(self.root), str(paths.unit_dir("sample")), **kwargs)

    def rollout(self, sid=SID, cwd=None, source="cli", extra=()):
        path = session._root() / "sessions" / "2000" / "01" / "01" / ("rollout-timestamp-" + sid + ".jsonl")
        self.jsonl(path, [{"type": "session_meta", "payload": {"id": sid, "cwd": str(cwd or self.root), "source": source}}, *extra])
        return str(path)

    def test_argv_matrix(self):
        for mode in ("tui", "exec"):
            for resume in (False, True):
                for permission in ("ask", "auto", "unattended"):
                    with self.subTest(mode=mode, resume=resume, permission=permission):
                        spec = self.spec(mode=mode, permission=permission, resume_id=SID if resume else None)
                        plan = (self.rt.resume if resume else self.rt.launch)(spec)
                        self.assertEqual(plan.argv[0], "codex")
                        self.assertEqual("--dangerously-bypass-approvals-and-sandbox" in plan.argv, permission == "unattended")
                        self.assertNotIn("-m", plan.argv)
                        self.assertFalse(any(a.startswith("model_context_window=") for a in plan.argv))
                        if resume and mode == "exec":
                            self.assertEqual(plan.stdin, "/dev/null")
                            self.assertNotIn("-s", plan.argv)
                            self.assertNotIn("--approve-for-me", plan.argv)
                            self.assertEqual(plan.argv[-1], SID)
                        if resume and mode == "tui":
                            self.assertIn('tui.resume_cwd="current"', plan.argv)
                            self.assertEqual(plan.argv[-2:], ["resume", SID])

    def test_developer_instructions_and_window(self):
        brief = 'Line one "quoted"\nLine two λ \\ slash'
        plan = self.rt.launch(self.spec(brief=brief, model="custom-model", effort="high", ctx_limit=700_000, prompt="go"))
        arg = next(a for a in plan.argv if a.startswith("developer_instructions="))
        self.assertEqual(json.loads(arg.split("=", 1)[1]), brief)
        import tomllib
        self.assertEqual(tomllib.loads(arg)["developer_instructions"], brief)
        self.assertIn("model_context_window=796842", plan.argv)
        self.assertIn("model_auto_compact_token_limit=700000", plan.argv)
        self.assertIn("custom-model", plan.argv)
        self.assertEqual(plan.argv[-1], "go")
        self.assertNotIn("config.toml", plan.files)

    def test_no_trust_override_until_verified(self):
        with mock.patch.object(self.rt, "probe", return_value={}):
            plan = self.rt.launch(self.spec())
        self.assertFalse(any("trust_level" in a for a in plan.argv))

    def test_exec_add_dir(self):
        plan = self.rt.launch(self.spec(mode="exec", prompt="hello", extra_dirs=["/tmp/common"]))
        self.assertIn("--add-dir", plan.argv)
        self.assertEqual(plan.argv[-1], "-")
        self.assertEqual(plan.files[plan.stdin], "hello")

    def test_permission_roundtrip(self):
        for unit_mode in ("tui", "exec", "exec_resume"):
            for mode in ("ask", "auto", "unattended"):
                args = ["codex", "-m", "custom-model", "-c", 'model_reasoning_effort="high"', *self.rt.permission_argv(mode, unit_mode)]
                expected = "ask" if mode == "auto" and unit_mode == "exec_resume" else mode
                self.assertEqual(self.rt.parse_observed(args), {"model": "custom-model", "effort": "high", "permission": expected})
        with mock.patch.object(self.rt, "probe", return_value={}):
            with self.assertRaises(Unsupported):
                self.rt.permission_argv("auto", "tui")
        self.assertIsNone(self.rt.hook_settings(self.spec(), []))
        self.assertIsNone(self.rt.hook_response("anything", {}))

    def test_window_table_and_boundaries(self):
        self.assertEqual(size_window(None, None), {})
        self.assertEqual(size_window(None, 200_000), {"model_context_window": 272000, "model_auto_compact_token_limit": 200000})
        for base, maximum, pct, limit, window, compact in [
                (272_000, 1_000_000, .95, 700_000, 796_842, 700_000),
                (272_000, 1_000_000, .95, 920_000, 1_000_000, 920_000),
                (200_000, 400_000, .9, 300_000, 393_333, 300_000)]:
            self.assertEqual(_window(ModelInfo("custom", window=base, max_window=maximum, compact_pct=pct), limit),
                             {"model_context_window": window, "model_auto_compact_token_limit": compact})
        for limit in (49_999, 228_401, -1):
            with self.assertRaises(errors.AirshipError) as cm:
                size_window(None, limit)
            self.assertEqual(cm.exception.code, "invalid_ctx_limit")
        self.assertEqual(size_window(None, 228_400)["model_auto_compact_token_limit"], 228_400)

    def test_exact_selection_and_ambiguity(self):
        good = self.rollout()
        child = self.rollout(CHILD, source={"subagent": {"thread_spawn": {"parent_thread_id": SID}}})
        self.assertEqual(session.select([good, child], str(self.root)), good)
        self.assertIsNone(session.select([good], str(self.root / "wrong")))
        self.assertIsNone(session.select([good, self.rollout("cccccccc-dddd-eeee-ffff-aaaaaaaaaaaa")], str(self.root)))
        self.assertIsNone(session.select([child], str(self.root)))
        self.assertEqual(session.select([good, good], str(self.root)), good)

    def test_compressed_degrades_without_guessing_tokens(self):
        zst = session._root() / "sessions" / ("rollout-time-" + SID + ".jsonl.zst")
        store.write_bytes(zst, b"\x28\xb5\x2f\xfdcompressed")
        self.assertTrue(session.is_rollout(str(zst)))
        self.assertEqual(session.select([str(zst)], str(self.root)), str(zst))
        self.assertEqual(session._meta(str(zst))["id"], SID)
        self.assertIsNone(session.ctx_tokens(str(zst)))
        self.assertIsNone(session.turn(str(zst))["active"])
        self.assertEqual(session.last_step(str(zst)), "")

    def test_open_files_discovery_and_recheck(self):
        good = self.rollout()
        pv = self.pane("codex")
        self.processes.files[900001] = [good]
        cache = {}
        self.assertEqual(self.rt.observe(pv, {}, cache).session_id, SID)
        self.assertEqual(pv.capture.call_count, 1)
        changed = self.rollout(CHILD)
        self.processes.files[900001] = [changed]
        self.assertEqual(self.rt.observe(pv, {}, cache).session_id, SID)
        self.clock.advance(601)
        self.assertEqual(self.rt.observe(pv, {}, cache).session_id, CHILD)
        self.assertEqual(self.rt.session_id(pv, {}), CHILD)
        self.processes.files[900001] = [good, changed]
        self.assertIsNone(self.rt.session_id(pv, {}))
        self.assertIsNone(self.rt.session_id(pv, {"session_id": SID}))

    def test_discovery_cache_is_scoped_to_launch_and_worktree(self):
        good = self.rollout()
        pv = self.pane("codex")
        self.processes.files[900001] = [good]
        cache = {}
        self.assertEqual(self.rt.observe(pv, {"launch_id": "first"}, cache).session_id, SID)
        changed = self.rollout(CHILD)
        self.processes.files[900001] = [changed]
        # Same pane and pid can survive a launch replacement; do not reuse its id.
        self.assertEqual(self.rt.observe(pv, {"launch_id": "second"}, cache).session_id, CHILD)
        self.assertIsNone(self.rt.observe(pv, {"launch_id": "second", "dir": str(self.root / "elsewhere")}, cache).session_id)

    def test_discovery_cache_is_scoped_to_socket_and_survives_json(self):
        good = self.rollout()
        pv = self.pane("codex")
        self.processes.files[900001] = [good]
        cache = {}
        self.assertEqual(self.rt.observe(pv, {}, cache).session_id, SID)
        cache = json.loads(json.dumps(cache))
        changed = self.rollout(CHILD)
        self.processes.files[900001] = [changed]
        self.assertEqual(self.rt.observe(pv, {}, cache).session_id, SID)
        pv.row.socket = "/tmp/another-fake-socket"
        self.assertEqual(self.rt.observe(pv, {}, cache).session_id, CHILD)

    def test_transcript_source_retries_incomplete_header_without_directory_change(self):
        pv = self.pane("codex")
        path = Path(self.rollout())
        contents = path.read_text()
        path.write_text("")
        st = {"pane_pid": pv.row.pane_pid, "dir": str(self.root), "launch_id": "first"}
        cache = {}
        self.assertEqual(self.rt.transcript_source(st, cache), (None, None))
        # An fd opens and session_meta lands after the directory change was seen.
        before = path.parent.stat().st_mtime_ns
        path.write_text(contents)
        self.processes.files[900001] = [str(path)]
        self.assertEqual(path.parent.stat().st_mtime_ns, before)
        self.assertEqual(self.rt.transcript_source(st, cache), (None, None))
        # ASSUMED(A five-second retry bounds discovery cost while a session is unpublished.)
        self.clock.advance(5)
        self.assertEqual(self.rt.transcript_source(st, cache), (SID, str(path)))

    def test_turn_tokens_last_step_and_priority(self):
        path = self.rollout(extra=[{"type": "event_msg", "timestamp": "2000-01-01T00:00:00Z", "payload": {"type": "task_started"}},
                                   {"type": "event_msg", "payload": {"type": "token_count", "info": {"last_token_usage": {"input_tokens": 123}}}}])
        pv = self.pane("codex")
        self.processes.files[900001] = [path]
        obs = self.rt.observe(pv, {}, {})
        self.assertEqual(obs.activity, "working")
        self.assertEqual(obs.ctx_tokens, 123)
        self.assertEqual(self.rt.ready_for_input(pv, {}, obs), "busy")
        self.jsonl(Path(path), [{"type": "event_msg", "payload": {"type": "task_complete", "last_agent_message": "Done. Continue?"}}])
        obs = self.rt.observe(pv, {}, {})
        self.assertEqual(obs.activity, "asked")
        self.assertEqual(self.rt.ready_for_input(pv, {}, obs), "")
        pv = self.pane("codex", "Allow?\n❯ 1. Yes, proceed\n2. No, cancel\nEnter to confirm · Esc to cancel")
        obs = self.rt.observe(pv, {}, {})
        self.assertEqual(obs.activity, "needs_you")
        self.assertEqual(self.rt.ready_for_input(pv, {}, obs), "dialog open")

    def test_current_tui_working_indicator_overrides_composer_and_completed_turn(self):
        fixtures = Path(__file__).resolve().parents[1] / "fixtures/screens/codex/synthetic-v1"
        completed = self.rollout(extra=[
            {"type": "event_msg", "timestamp": 1, "payload": {"type": "task_started"}},
            {"type": "event_msg", "timestamp": 2, "payload": {"type": "task_complete"}}])
        for name in ("busy--working", "busy--working-tip", "idle--working-completed"):
            for known in (False, True):
                with self.subTest(fixture=name, known=known):
                    self.processes.files[900001] = [completed] if known else []
                    pv = self.pane("codex", (fixtures / (name + ".txt")).read_text())
                    st = {"session_id": SID if known else None}
                    obs = self.rt.observe(pv, st, {})
                    busy = name.startswith("busy")
                    self.assertEqual(obs.activity, "working" if busy else "idle")
                    self.assertEqual(obs.turn_active, False if known else None)
                    self.assertEqual(self.rt.ready_for_input(pv, st, obs), "busy" if busy else "")
                    self.assertEqual(self.rt.idle_reason(obs, pv), "busy" if busy else "")
                    self.assertEqual(obs.draft, "")

    def test_rollout_latest_turn_state_wins_over_idle_screen(self):
        path = self.rollout()
        pv = self.pane("codex", "› ")
        self.processes.files[900001] = [path]
        st = {"session_id": SID}
        for i, (kind, active) in enumerate((("task_started", True), ("task_complete", False),
                                          ("task_started", True), ("turn_aborted", False))):
            with self.subTest(kind=kind, sequence=i):
                store.append_jsonl(path, {"type": "event_msg", "timestamp": i + 1, "payload": {"type": kind}})
                # Only event_msg records describe task lifecycle, even when a
                # response item's payload happens to use a lifecycle type name.
                store.append_jsonl(path, {"type": "response_item", "payload": {
                    "type": "task_complete" if active else "task_started"}})
                obs = self.rt.observe(pv, st, {})
                self.assertEqual(obs.turn_active, active)
                self.assertEqual(obs.activity, "working" if active else "idle")
                self.assertEqual(self.rt.ready_for_input(pv, st, obs), "busy" if active else "")

    def test_recent_output_closes_gate_even_after_completed_turn(self):
        pv = self.pane("codex", frame="• Previous turn completed", tags={"window_activity": str(self.clock.time())})
        obs = self.rt.observe(pv, {}, {})
        self.assertEqual(self.rt.ready_for_input(pv, {}, obs), "busy")
        self.clock.advance(21)
        obs = self.rt.observe(pv, {}, {})
        self.assertEqual(self.rt.ready_for_input(pv, {}, obs), "")

    def test_exec_events(self):
        events = [({"type": "thread.started", "thread_id": SID}, "session"),
                  ({"type": "item.completed", "item": {"type": "agent_message", "text": "done"}}, "message"),
                  ({"type": "item.completed", "item": {"type": "command_execution", "text": "sandbox denied command"}}, "denied"),
                  ({"type": "event_msg", "payload": {"type": "token_count", "info": {"last_token_usage": {"input_tokens": 5}}}}, "tokens"),
                  ({"type": "turn.completed", "usage": {"input_tokens": 5}}, "done"),
                  ({"type": "turn.failed", "error": {"message": "failure"}}, "error")]
        for event, expected in events:
            self.assertEqual(self.rt.parse_exec_line(json.dumps(event)).kind, expected)
        for line in ("bad", "[]", "{}"):
            self.assertIsNone(self.rt.parse_exec_line(line))

    def test_move_with_child_rollout_and_index(self):
        path = self.rollout()
        child = self.rollout(CHILD, source={"subagent": {"thread_spawn": {"parent_thread_id": SID}}})
        store.append_jsonl(session._root() / "session_index.jsonl", {"id": SID, "thread_name": "example"})
        unit = Unit("sample", "local", runtime="codex", session_id=SID, dir=str(self.root))
        ref = self.rt.session_ref(unit, None)
        self.assertEqual(set(ref.files), {path, child})
        self.assertEqual(self.rt.session_quiescent(ref), "")
        blob = self.rt.export_session(ref, str(self.root / "bundle"))
        self.assertEqual(blob["index_line"]["id"], SID)
        with mock.patch.dict(os.environ, {"CODEX_HOME": str(self.root / "destination")}):
            created = self.rt.import_session(blob, str(self.root / "bundle"), str(self.root))
            self.assertEqual(len([item for item in created if item["kind"] == "file"]), 2)
            self.assertEqual(created[-1]["record"]["kind"], "session_index")
            self.assertEqual(self.rt.verify_session_files(blob, str(self.root)), "")
            self.assertEqual(self.rt.import_session(blob, str(self.root / "bundle"), str(self.root)), [])
            self.assertEqual(len(store.read_jsonl(session._root() / "session_index.jsonl")), 1)
        self.assertEqual(self.rt.carry_strategy(ref, {})[0], "resume")
        self.assertEqual(self.rt.carry_strategy(SessionRef(SID), {})[0], "handoff")
        self.assertEqual(self.rt.carry_strategy(SessionRef(None), {})[0], "fresh")

    def test_verify_requires_exact_open_rollout_and_ready(self):
        path = self.rollout()
        pv = self.pane("codex")
        self.assertTrue(self.rt.verify_resumed(pv, SID, 0, 0))
        self.processes.files[900001] = [path]
        self.assertEqual(self.rt.verify_resumed(pv, SID, 0, 0), "")
        self.assertEqual(self.rt.verify_resumed(pv, CHILD, 0, 0), "different session id")
        pv = self.pane("codex", "Working directory · resume")
        self.assertEqual(self.rt.verify_resumed(pv, SID, 0, 0), "picker dialog open")

    def test_submitted_requires_empty_input_and_turn_evidence(self):
        server = FakeServer()
        row = server.new_session("sample", ["codex"], cwd=str(self.root))
        server.screens[row.pane_id] = "❯ still a draft\nesc to interrupt"
        self.assertFalse(self.rt.submitted(server, row.pane_id, {}, 0))
        server.screens[row.pane_id] = "❯ \x1b[2msuggestion\x1b[0m\nesc to interrupt"
        self.assertTrue(self.rt.submitted(server, row.pane_id, {}, 0))


class TestCodexRoster(_RuntimeTest):
    def test_native_fields_and_cache_fallback(self):
        store.write_json(session._root() / "models_cache.json", {"models": [
            {"slug": "custom-model", "display_name": "Custom", "context_window": 300_000, "max_context_window": 800_000,
             "effective_context_window_percent": 95, "supported_reasoning_levels": [{"effort": "low"}, {"effort": "high"}],
             "default_reasoning_level": "high", "visibility": "list", "priority": 1},
            {"slug": "hidden-model", "visibility": "hidden", "priority": 0}]})
        models = roster.roster(refresh=True)
        self.assertEqual(models[0].id, "custom-model")
        self.assertEqual(models[0].compact_pct, .95)
        self.assertEqual(models[0].efforts, ["low", "high"])
        self.assertTrue(models[1].hidden)
        self.runner.reset_mock()
        self.assertEqual(len(roster.roster()), 2)
        self.runner.assert_not_called()

    def test_live_roster_wins(self):
        self.runner.return_value = util.Proc(0, json.dumps({"models": [{"slug": "native-model"}]}), "")
        self.assertEqual(roster.roster(refresh=True)[0].id, "native-model")
        self.assertEqual(self.runner.call_args.args[0], ["codex", "debug", "models"])

    def test_probe_does_not_assume_trust_or_hooks(self):
        flags = caps.probe("codex", "1", "--approve-for-me")
        self.assertTrue(flags["approve_for_me"])
        self.assertFalse(flags["trust_override"])
        self.assertFalse(flags["codex_hooks"])

    def test_default_model_comes_from_user_config(self):
        rt = Codex()
        models = [ModelInfo("first", window=100_000, efforts=["low"]), ModelInfo("configured", window=500_000, efforts=["high"])]
        with mock.patch.object(rt, "roster", return_value=models):
            store.write_text(session._root() / "config.toml", 'model = "configured"\n')
            self.assertEqual(rt.context_window(None), 500_000)
            self.assertEqual(rt.efforts(None), ["high"])
            self.assertIsNone(rt.context_window("unknown"))
            store.write_text(session._root() / "config.toml", "invalid [ config")
            self.assertEqual(rt.context_window(None), 100_000)
