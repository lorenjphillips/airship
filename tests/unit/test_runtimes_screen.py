import unittest
from pathlib import Path

from airship.runtimes import screen
from airship.runtimes.claude import dialogs as claude
from airship.runtimes.codex import dialogs as codex

FIXTURES = Path(__file__).resolve().parents[1] / "fixtures" / "screens"


class TestScreen(unittest.TestCase):
    def test_dim_and_color_parameters(self):
        cases = [("before\x1b[2mdim\x1b[22mafter", "beforeafter"),
                 ("❯ \x1b[38;2;2;22;0mtyped\x1b[0m", "❯ typed"),
                 ("\x1b[2;38;5;22mhidden\x1b[0mvisible", "visible"),
                 ("\x1b[2mhidden\x1b[38;2;0;22;0mstill hidden\x1b[22mshown", "shown"),
                 ("\x1b[2mhidden\x1b[mplain", "plain")]
        for raw, expected in cases:
            with self.subTest(raw=raw):
                self.assertEqual(screen.undimmed(raw), expected)

    def test_input_draft(self):
        self.assertEqual(screen.input_draft("│ ❯ \x1b[2msuggestion\x1b[0m │"), "")
        self.assertEqual(screen.input_draft("❯ old\n› new\nfooter"), "new")
        self.assertEqual(screen.input_draft("❯ old\n" + "footer\n" * 26), "")
        self.assertEqual(screen.input_draft("│ > multi word draft │"), "multi word draft")

    def test_selected_dialog_option_is_not_an_input_draft(self):
        self.assertEqual(screen.input_draft("Allow?\n❯ 1. Yes, proceed\n  2. No, cancel\nEsc to cancel"), "")
        self.assertEqual(screen.input_draft("❯ 1. Fix the test"), "1. Fix the test")

    def test_last_and_busy(self):
        self.assertEqual(screen.last_line("hello\n────\n❯\nPane is dead (0)\n"), "hello")
        self.assertEqual(screen.last_line("a" * 200), "a" * 160)
        self.assertTrue(screen.busy_hint("Working · ESC to interrupt"))
        self.assertFalse(screen.busy_hint("esc to interrupt\n" + "footer\n" * 12))

    def test_questions(self):
        for text, expected in [("I checked. **Should I continue?**", "Should I continue?"),
                               ("Why? Because it passed.", ""), ("`Done?`", "Done?"),
                               ("A heading:\nWhich path?", "Which path?")]:
            self.assertEqual(screen.question_tail(text), expected)

    def test_fixture_dialogs(self):
        for runtime, parser in (("claude", claude), ("codex", codex)):
            for file in (FIXTURES / runtime).rglob("*.txt"):
                with self.subTest(file=file):
                    raw = file.read_text()
                    kind = file.stem.split("--", 1)[0]
                    b = parser.detect(raw)
                    if kind in ("idle", "draft", "busy"):
                        self.assertIsNone(b)
                        if kind == "draft":
                            self.assertEqual(screen.input_draft(raw), "unfinished thought")
                        elif kind == "idle":
                            self.assertEqual(screen.input_draft(raw), "")
                    else:
                        self.assertIsNotNone(b)
                        self.assertEqual(b.kind, kind)
                        self.assertEqual(b.fingerprint, parser.fingerprint(b.kind, b.text, b.options))
                        if kind not in ("login", "picker"):
                            self.assertEqual(len(b.options), 2)

    def test_old_dialog_outside_tail(self):
        self.assertIsNone(claude.detect("Allow?\n❯ 1. Yes\nEsc to cancel\n" + "current text\n" * 20))
        self.assertIsNone(codex.detect("Yes, proceed\n" + "current text\n" * 21))

    def test_fingerprint_changes(self):
        self.assertNotEqual(claude.fingerprint("permission", "Allow?", ["yes"]), claude.fingerprint("permission", "Allow?", ["no"]))

    def test_special_dialog_text_ignores_surrounding_conversation_and_prompts(self):
        cases = ((claude, "login", "Not logged in · Run /login"),
                 (claude, "trust", "Do you trust the files in this folder?"),
                 (claude, "bypass_confirm", "Enable bypass permissions"),
                 (claude, "picker", "Select a conversation"),
                 (codex, "login", "Sign in with ChatGPT"),
                 (codex, "trust", "Trust this folder?"),
                 (codex, "picker", "Select a session to resume"))
        for detector, kind, line in cases:
            with self.subTest(kind=kind, detector=detector.__name__):
                raw = "Unrelated task finished. Should we continue?\n✻ Finished in 2m 52s\n" + line + "\nexample-session"
                blocked = detector.detect(raw)
                self.assertEqual((blocked.kind, blocked.text), (kind, line))
                self.assertEqual(blocked.fingerprint, detector.fingerprint(kind, line, blocked.options))
