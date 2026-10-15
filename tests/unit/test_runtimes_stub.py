import json
import os
import subprocess
import sys
from pathlib import Path
from unittest import mock

from airship import errors, paths, store
from airship.model import LaunchSpec, Unit
from airship.runtimes.stub.adapter import Stub
from airship.runtimes.stub import tui
from airship.runtimes.claude import session as claude_session
from airship.runtimes.codex import session as codex_session
from tests.fakes import FakeServer
from tests.unit.test_runtimes_base import _RuntimeTest

SID = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"


class TestStub(_RuntimeTest):
    def setUp(self):
        super().setUp()
        self.rt = Stub()

    def spec(self, **kwargs):
        return LaunchSpec("sample", "agent", str(self.root), str(paths.unit_dir("sample")), **kwargs)

    def run_tui(self, args, text=""):
        result = subprocess.run([sys.executable, "-m", "airship.runtimes.stub.tui", *args], input=text, text=True, capture_output=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result

    def test_launch_uses_internal_command_and_stub_hooks(self):
        for mode in ("tui", "exec"):
            for resume in (False, True):
                for permission in ("ask", "auto", "unattended"):
                    with self.subTest(mode=mode, resume=resume, permission=permission):
                        spec = self.spec(mode=mode, permission=permission, session_id=SID, resume_id=SID if resume else None)
                        plan = (self.rt.resume if resume else self.rt.launch)(spec)
                        self.assertIn("_stub-tui", plan.argv)
                        settings = json.loads(plan.files[str(paths.unit_dir("sample") / "settings.json")])
                        command = settings["hooks"]["Stop"][0]["hooks"][0]["command"]
                        self.assertIn("hook stub Stop", command)
                        self.assertEqual("--dangerously-skip-permissions" in plan.argv, permission == "unattended")
        self.assertFalse(claude_session._root().with_suffix(".json").exists())

    def test_native_exec_directives_transcript_and_verbatim(self):
        text = "  keep leading and trailing  \n\n@reply Continue?\n@tokens 250000\n@handoff\n"
        result = self.run_tui(["-p", "--session-id", SID], text)
        events = [json.loads(l) for l in result.stdout.splitlines()]
        self.assertEqual(events[0]["session_id"], SID)
        self.assertEqual(events[-1]["usage"]["input_tokens"], 250000)
        directory = paths.unit_dir("sample")
        self.assertEqual(store.read_jsonl(directory / "stub-received.jsonl"), [{"text": text}])
        self.assertEqual((directory / "handoff.md").read_text(), "Continue?")
        state = store.read_json(directory / "stub-state.json")
        self.assertEqual(state["received"], 1)
        self.assertEqual(state["status"], "idle")
        self.assertEqual(self.rt.ctx_tokens(self.rt.transcript(SID, str(self.root))), 250000)
        self.assertEqual(self.rt.last_step(self.rt.transcript(SID, str(self.root))), "Continue?")

    def test_codex_emulation_writes_real_rollout(self):
        self.run_tui(["--emulate", "codex", "exec", "--json", "-"], "@reply Ready?\n@tokens 150000")
        received = store.read_json(paths.unit_dir("sample") / "stub-state.json")
        path = codex_session.rollout_path(received["session_id"])
        self.assertIsNotNone(path)
        self.assertEqual(codex_session.select([path], os.getcwd()), path)
        self.assertEqual(codex_session.ctx_tokens(path), 150000)
        self.assertFalse(codex_session.turn(path)["active"])
        self.assertEqual(codex_session.last_step(path), "Ready?")
        with mock.patch.dict(os.environ, {"AIRSHIP_STUB_ZST": "1"}):
            self.run_tui(["--emulate", "codex", "exec", "-"], "@tokens 150000")
            state = store.read_json(paths.unit_dir("sample") / "stub-state.json")
            compressed = codex_session.rollout_path(state["session_id"])
            self.assertTrue(compressed.endswith(".jsonl.zst"))
            self.assertIsNone(codex_session.ctx_tokens(compressed))

    def test_claude_emulation_writes_transcript_and_runs_hooks(self):
        directory = paths.unit_dir("sample")
        marker = self.root / "hooks.jsonl"
        hook_script = self.root / "hook.py"
        hook_script.write_text("import json,sys\nwith open(sys.argv[1], 'a') as f: f.write(json.dumps({'event':sys.argv[2], 'payload':json.load(sys.stdin)})+'\\n')\n")
        import shlex
        settings = self.rt.hook_settings(self.spec(), [sys.executable, str(hook_script), str(marker)])
        store.write_json(directory / "settings.json", settings)
        self.run_tui(["--emulate", "claude", "-p", "--session-id", SID, "--settings", str(directory / "settings.json")], "@reply Done\n@tokens 42")
        records = store.read_jsonl(marker)
        self.assertEqual([r["event"] for r in records], ["SessionStart", "UserPromptSubmit", "Stop", "SessionEnd"])
        self.assertEqual(records[0]["payload"]["source"], "startup")
        self.assertTrue(all(r["payload"]["session_id"] == SID for r in records))
        path = claude_session.transcript(SID, os.getcwd())
        self.assertEqual(claude_session.ctx_tokens(path), 42)
        self.assertEqual(claude_session.last_assistant_text(path), "Done")
        self.assertFalse(any((claude_session._root() / "sessions").glob("*.json")))

    def test_session_start_context_receipt_preserves_answer_bytes(self):
        directory = paths.unit_dir("sample")
        script = self.root / "context-hook.py"
        text = "Context\n[answer d-123456abcdef] Q: Continue? — A: Keep  these spaces."
        response = {"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": text}}
        script.write_text("import json,sys\njson.load(sys.stdin)\nif sys.argv[-1]=='SessionStart': print(" + repr(json.dumps(response)) + ")\n")
        settings = self.rt.hook_settings(self.spec(), [sys.executable, str(script)])
        store.write_json(directory / "settings.json", settings)
        self.run_tui(["-p", "--session-id", SID, "--settings", str(directory / "settings.json")], "")
        records = store.read_jsonl(directory / "stub-received.jsonl")
        self.assertEqual(records[0], {"text": text, "via": "hook_session_start"})

    def test_clear_events_and_stop_block(self):
        marker = self.root / "hook-events.jsonl"
        script = self.root / "hook.py"
        script.write_text("import json,sys\np=json.load(sys.stdin)\nwith open(sys.argv[1], 'a') as f: f.write(json.dumps({'event':sys.argv[2], 'payload':p})+'\\n')\nif sys.argv[2]=='Stop' and p.get('last_assistant_message')=='first': print(json.dumps({'decision':'block','reason':'@reply second'}))\n")
        settings = self.rt.hook_settings(self.spec(), [sys.executable, str(script), str(marker)])
        file = paths.unit_dir("sample") / "settings.json"
        store.write_json(file, settings)
        self.run_tui(["-p", "--session-id", SID, "--settings", str(file)], "@reply first")
        self.assertEqual(self.rt.last_step(self.rt.transcript(SID, str(self.root))), "second")
        self.run_tui(["-p", "--resume", SID, "--settings", str(file)], "/clear")
        starts = [r["payload"]["source"] for r in store.read_jsonl(marker) if r["event"] == "SessionStart"]
        self.assertEqual(starts, ["startup", "resume", "clear"])

    def test_pipe_tui_multiline_paste_and_nosubmit(self):
        text = "@nosubmit\r\x1b[200~  first\nsecond  \x1b[201~\r\r@draft unfinished thought\r@exit 0\r"
        self.run_tui(["--session-id", SID], text)
        rows = store.read_jsonl(paths.unit_dir("sample") / "stub-received.jsonl")
        self.assertEqual(rows[1]["text"], "  first\nsecond  ")
        self.assertEqual(len(rows), 4)

    def test_dialog_waits_for_digit_and_clears(self):
        result = self.run_tui(["--session-id", SID], "@dialog permission\r1@exit 0\r")
        self.assertIn("Allow this command?", result.stdout)
        self.assertEqual(store.read_json(paths.unit_dir("sample") / "stub-state.json")["status"], "idle")

    def test_argv_and_exec_last_message(self):
        out = self.root / "last.txt"
        args = ["--emulate", "codex", "exec", "resume", "--json", "-o", str(out), SID, "@reply resumed"]
        self.run_tui(args)
        self.assertEqual(out.read_text(), "resumed")
        self.assertEqual(store.read_json(paths.unit_dir("sample") / "stub-argv.json"), args)

    def test_observe_state_and_draft(self):
        directory = paths.unit_dir("sample")
        store.write_json(directory / "stub-state.json", {"session_id": SID, "status": "idle", "draft": "draft"})
        self.jsonl(directory / ("stub-session-" + SID + ".jsonl"), [{"type": "assistant", "message": {"content": [{"type": "text", "text": "Continue?"}], "usage": {"input_tokens": 42}}}])
        pv = self.pane("stub")
        obs = self.rt.observe(pv, {}, {})
        self.assertEqual(obs.activity, "asked")
        self.assertEqual(obs.ctx_tokens, 42)
        self.assertEqual(self.rt.ready_for_input(pv, {}, obs), "draft in input")
        self.assertEqual(pv.capture.call_count, 1)

    def test_move_plain_file_roundtrip_and_quiescence(self):
        self.run_tui(["-p", "--session-id", SID], "@reply Continue\n@tokens 42")
        unit = Unit("sample", "local", runtime="stub", session_id=SID, dir=str(self.root))
        ref = self.rt.session_ref(unit, None)
        self.assertEqual(self.rt.session_quiescent(ref), "")
        blob = self.rt.export_session(ref, str(self.root / "bundle"))
        with mock.patch.dict(os.environ, {"AIRSHIP_HOME": str(self.root / "destination-control")}):
            self.assertEqual(len(self.rt.import_session(blob, str(self.root / "bundle"), str(self.root))), 1)
            self.assertEqual(self.rt.last_step(self.rt.transcript(SID, str(self.root))), "Continue")
            self.assertEqual(self.rt.verify_session_files(blob, str(self.root)), "")
        self.processes.files[900001] = ref.files
        self.processes.add(900001, 1, "stub")
        self.assertTrue(self.rt.session_quiescent(ref))

    def test_handler_passthrough_and_exit(self):
        with mock.patch.object(tui, "main", return_value=7) as main:
            self.assertEqual(tui.cmd_stub_tui(None, type("Args", (), {"extra": ["-p", "--session-id", SID], "emulate": "claude"})()), {"exit": 7})
        main.assert_called_once_with(["--emulate", "claude", "-p", "--session-id", SID])

    def test_child_processes_and_hook_delegation(self):
        self.run_tui(["-p", "--session-id", SID], "@spawn " + sys.executable + " -c 'import time;time.sleep(30)'\n@hold")
        self.assertEqual(self.rt.normalize_hook("Stop", {"session_id": SID})[0], "stop")
        self.assertEqual(self.rt.hook_response("Stop", {"decision": "block", "reason": "continue"}), {"decision": "block", "reason": "continue"})

    def test_real_tmux_verbatim_delivery_on_throwaway_socket(self):
        import shlex
        import shutil
        import time
        import uuid
        from airship import util
        from airship.host.tmux import Server
        binary = shutil.which("tmux")
        if not binary:
            self.skipTest("tmux is not installed")
        socket = "airship-test-" + uuid.uuid4().hex
        prefix = [binary, "-L", socket, "-f", os.devnull]
        environment = {k: os.environ[k] for k in ("HOME", "AIRSHIP_HOME", "CLAUDE_CONFIG_DIR", "CODEX_HOME", "AIRSHIP_UNIT")}
        command = shlex.join(["env", *(k + "=" + v for k, v in environment.items()), sys.executable, "-m", "airship.runtimes.stub.tui", "--session-id", SID])
        subprocess.run([*prefix, "new-session", "-d", "-s", "sample", "-x", "100", "-y", "25", command], check=True, capture_output=True, stdin=subprocess.DEVNULL)
        self.addCleanup(lambda: subprocess.run([*prefix, "kill-server"], stdin=subprocess.DEVNULL, capture_output=True))
        statefile = paths.unit_dir("sample") / "stub-state.json"
        end = time.monotonic() + 5
        while not statefile.exists() and time.monotonic() < end:
            time.sleep(.02)
        self.assertTrue(statefile.exists())
        server = Server(socket)
        prev_clock = util.set_clock(None)
        try:
            with mock.patch.object(util, "run", side_effect=util._system_run):
                pane = server.panes()[0].pane_id
                # The initial state file precedes raw mode and bracketed-paste setup.
                end = time.monotonic() + 5
                while "Type a message" not in server.capture(pane) and time.monotonic() < end:
                    time.sleep(.02)
                self.assertIn("Type a message", server.capture(pane))
                text = "@busy 0.3\n@reply Ready?\n@tokens 43\n\n  keep spacing λ  "
                self.rt.send(server, pane, text)
                # send acknowledges submission, not completion. The stub saves busy state
                # before processing directives; Ubuntu's tmux 3.4 exposes that race.
                end = time.monotonic() + 5
                state = store.read_json(statefile)
                while (state["received"] != 1 or state["status"] != "idle") and time.monotonic() < end:
                    time.sleep(.02)
                    state = store.read_json(statefile)
                received = store.read_jsonl(paths.unit_dir("sample") / "stub-received.jsonl")
                self.assertEqual(received, [{"text": text}])
                self.assertEqual(state["received"], 1)
                self.assertEqual(state["status"], "idle")
                self.assertEqual(state["tokens"], 43)
        finally:
            util.set_clock(prev_clock)

    def test_ask_and_lane_directives_use_cli(self):
        self.enterContext(mock.patch.object(tui._TUI, "_draw"))
        store.write_json(paths.config_file(), {"framework": "none"})
        app = tui._TUI(["--session-id", SID])
        try:
            app._turn("@ask Choose path? | First path\n@lane job echo hello")
        finally:
            app._close()
        calls = [c.args[0] for c in self.runner.call_args_list]
        self.assertTrue(any(a[-5:] == ["ask", "--question", "Choose path?", "--rec", "First path"] for a in calls))
        self.assertTrue(any(a[-6:] == ["lane", "run", "job", "--", "echo", "hello"] for a in calls))


class TestRuntimeImports(_RuntimeTest):
    def test_import_conflict_is_checked_before_any_file_is_created(self):
        bundle = self.root / "bundle"
        one = "sample/stub-session-one.jsonl"
        two = "sample/stub-session-two.jsonl"
        store.write_text(bundle / one, "first")
        store.write_text(bundle / two, "second")
        store.write_text(paths.unit_dir("sample") / Path(two).name, "conflict")
        with self.assertRaises(errors.AirshipError):
            Stub().import_session({"files": [one, two]}, str(bundle), str(self.root))
        self.assertFalse((paths.unit_dir("sample") / Path(one).name).exists())
        self.assertEqual((paths.unit_dir("sample") / Path(two).name).read_text(), "conflict")

    def test_import_rejects_source_and_destination_symlink_escape(self):
        bundle = self.root / "bundle"
        rel = "sample/stub-session-one.jsonl"
        store.write_text(bundle / rel, "first")
        outside = self.root / "outside"
        outside.mkdir()
        paths.unit_dir("sample").symlink_to(outside, target_is_directory=True)
        with self.assertRaises(errors.AirshipError):
            Stub().import_session({"files": [rel]}, str(bundle), str(self.root))
        self.assertFalse((outside / Path(rel).name).exists())
        paths.unit_dir("sample").unlink()
        (bundle / rel).unlink()
        (bundle / rel).symlink_to(outside / "missing")
        with self.assertRaises(errors.AirshipError):
            Stub().import_session({"files": [rel]}, str(bundle), str(self.root))

    def test_created_file_has_cleanup_digest_and_verification_checks_size(self):
        from airship import util
        bundle = self.root / "bundle"
        rel = "sample/stub-session-one.jsonl"
        store.write_text(bundle / rel, "first")
        blob = {"id": "one", "files": [{"path": rel, "bytes": 5}]}
        rt = Stub()
        created = rt.import_session(blob, str(bundle), str(self.root))
        self.assertEqual(created[0]["digest"], util.path_digest(created[0]["path"]))
        self.assertEqual(rt.verify_session_files(blob, str(self.root)), "")
        store.write_text(created[0]["path"], "changed")
        self.assertIn("size differs", rt.verify_session_files(blob, str(self.root)))
