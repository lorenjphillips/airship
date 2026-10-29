"""Real-shaped synthetic screen regressions; no native runtime is accessed."""
from pathlib import Path
from unittest.mock import patch

from airship import store
from airship.core import activity, notify, tick
from airship.model import PaneRow, PaneView
from airship.runtimes import screen
from airship.runtimes.claude import dialogs as claude, session
from airship.runtimes.claude.adapter import Claude
from airship.runtimes.codex import dialogs as codex
from airship.runtimes.codex.adapter import Codex
from tests.unit.test_runtimes_base import _RuntimeTest

FIXTURES = Path(__file__).resolve().parents[1] / "fixtures/dialogs"


class DialogSafety(_RuntimeTest):
    def test_login_screens_override_idle_and_close_the_ready_gate(self):
        screens = FIXTURES.parent / "screens"
        for rt in (Claude(), Codex()):
            for fixture in (screens / rt.name).rglob("login*.txt"):
                with self.subTest(runtime=rt.name, fixture=fixture.name):
                    pv = self.pane(rt.name, frame=fixture.read_text())
                    state = {"state": "idle"}
                    obs = rt.observe(pv, state, {})
                    self.assertEqual(obs.activity, "needs_you")
                    self.assertEqual(obs.blocked.kind, "login")
                    self.assertEqual(obs.blocked.source, "screen")
                    self.assertEqual(rt.ready_for_input(pv, state, obs), "dialog open")
                    self.assertEqual(pv.capture.call_count, 1)
                    self.assertTrue(any(pattern.search(line) for pattern in rt.blocking_screens["login"]
                                        for line in screen.dialog_lines(fixture.read_text())))

    def test_auth_words_in_output_leave_runtime_idle(self):
        for rt in (Claude(), Codex()):
            fixture = FIXTURES.parent / "screens" / rt.name / "synthetic-v1/idle--auth-output.txt"
            with self.subTest(runtime=rt.name):
                pv = self.pane(rt.name, frame=fixture.read_text())
                obs = rt.observe(pv, {"state": "idle"}, {})
                self.assertIsNone(obs.blocked)
                self.assertEqual(obs.activity, "idle")

    def test_login_blocks_fire_deduplicated_urgent_notifications(self):
        for rt, name in ((Claude(), "login--expired"), (Codex(), "login--refresh-expired")):
            fixture = FIXTURES.parent / "screens" / rt.name / "synthetic-v1" / (name + ".txt")
            blocked = rt.observe(self.pane(rt.name, frame=fixture.read_text()), {"state": "idle"}, {}).blocked
            with patch.object(notify, "_desktop"), patch.object(notify, "_command"):
                tick._blocked(rt.name, blocked, False)
                tick._blocked(rt.name, blocked, False)
            events = [event for event in notify._recent() if event["unit"] == rt.name]
            self.assertEqual(len(events), 1)
            self.assertEqual((events[0]["type"], events[0]["level"], events[0]["data"]["kind"]),
                             ("blocked", "urgent", "login"))

    def test_rules_never_become_reasons_and_selection_does_not_change_identity(self):
        frame = (FIXTURES / "claude-permission.txt").read_text()
        blocked = claude.detect(frame)
        self.assertEqual(blocked.text, "Read(src/sample.py) — Do you want to proceed?")
        self.assertEqual(len(blocked.options), 4)
        moved = frame.replace("❯ 1.", "  1.").replace("  3.", "❯ 3.")
        self.assertEqual(claude.detect(moved).fingerprint, blocked.fingerprint)
        self.assertEqual(claude.choose_key(frame, 3), "Down")
        self.assertEqual(claude.choose_key(moved, 3), "Enter")
        self.assertEqual(claude.choose_key(moved, 1), "Up")

    def test_codex_highlighted_trust_accepts_enter(self):
        frame = (FIXTURES / "codex-trust.txt").read_text()
        self.assertEqual(codex.detect(frame).kind, "trust")
        self.assertEqual(codex.choose_key(frame, 1), "Enter")
        self.assertEqual(codex.choose_key(frame, 2), "Down")
        self.assertEqual(screen.input_draft(frame), "")

    def test_transcript_words_and_closed_menus_never_block(self):
        for name, parser in (("claude", claude), ("codex", codex)):
            frame = (FIXTURES / (name + "-transcript.txt")).read_text()
            self.assertIsNone(parser.detect(frame))
            self.assertIsNone(parser.choose_key(frame, 1))
        for text in ("⏺ I'll run it via a login shell", "• Run codex login to authenticate",
                     "⏺ Enable bypass permissions?", "• Trust this folder?", "⏺ We trust the files", "⏺ Enable dangerous mode?"):
            self.assertIsNone(claude.detect(text)); self.assertIsNone(codex.detect(text))

    def test_wrapped_options_keep_the_complete_payload(self):
        frame = "Allow?\n❯ 1. Yes, allow reading from\n  the project directory\n  2. No\nEnter to confirm · Esc to cancel"
        self.assertEqual(claude.detect(frame).options, ["Yes, allow reading from the project directory", "No"])
        self.assertIsNotNone(claude.detect("❯ Previous request\n" + frame))
        described = frame.replace("the project directory", "describe the project directory")
        self.assertEqual(claude.detect(described).options[0], "Yes, allow reading from describe the project directory")

    def test_live_composer_overrides_stale_native_and_hook_waiting(self):
        pv = self.pane(frame="❯ \x1b[2mType a message\x1b[0m")
        store.write_json(session._root() / "sessions/900001.json", {"pid": 900001, "sessionId": "sample", "status": "waiting", "waitingFor": "permission_prompt"})
        state = {"state": "waiting", "notify_type": "permission_prompt", "blocked": {"kind": "permission", "text": "old"}}
        rt = Claude()
        self.assertIsNone(rt.blocked(pv, state))
        self.assertEqual(rt.observe(pv, state, {}).activity, "idle")

    def test_shell_wrapped_and_descendant_agents_are_recognized(self):
        for name, adapter in (("claude", Claude()), ("codex", Codex())):
            for args in (f"zsh -lc 'exec {name} --resume sample'", f"/bin/bash -c '{name}'"):
                self.assertTrue(adapter.detect(args))
            self.assertFalse(adapter.detect(f"zsh -lc 'echo {name}'"))
            row = PaneRow("default", "/tmp/disposable", "shell-wrapper", 0, "%9", pane_pid=1, command="zsh")
            for processes in ([{"pid": 1, "args": f"zsh -lc 'exec {name}'"}],
                              [{"pid": 1, "args": "zsh"}, {"pid": 2, "args": name}]):
                pv = PaneView(row, processes, lambda *a, **k: "❯ ")
                self.assertEqual(activity._runtime(pv)[0], name)
                with patch.object(adapter, "observe") as observe:
                    observe.return_value.activity = "idle"
                    with patch("airship.runtimes.get", return_value=adapter):
                        activity.pane_activity(pv)
                    observe.assert_called_once()

    def test_fresh_codex_input_does_not_wait_for_recency_timeout(self):
        rt = Codex()
        pv = self.pane("codex", frame="› \x1b[2mType a message\x1b[0m", tags={"window_activity": str(self.clock.time())})
        obs = rt.observe(pv, {"started": self.clock.time()}, {})
        self.assertEqual(obs.activity, "idle")
        self.assertEqual(rt.ready_for_input(pv, {}, obs), "")
        busy = self.pane("codex", frame="Working · esc to interrupt\n›", tags={"window_activity": str(self.clock.time())})
        self.assertEqual(rt.ready_for_input(busy, {}, rt.observe(busy, {}, {})), "busy")
