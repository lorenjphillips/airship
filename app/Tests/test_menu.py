"""The menu bar's conflict audit: `AIRSHIP_DUMP_MENU=1` prints every item with its key and exits non-zero on a
duplicate key equivalent. Runs against the debug binary when one has been built (`swift build`); skips otherwise.
Mock mode starts no CLI, tmux server or agent, and `HOME` is a throwaway directory."""
from pathlib import Path
import sys
sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from tests import bootstrap  # noqa: F401
import os
import re
import json
import shutil
import subprocess
import tempfile
import unittest


APP = Path(__file__).resolve().parents[1]


def binary():
    swift = shutil.which("swift")
    if not swift:
        return None
    try:
        out = subprocess.run([swift, "build", "--show-bin-path"], cwd=APP, stdin=subprocess.DEVNULL,
                             capture_output=True, text=True, timeout=120)
    except (OSError, subprocess.SubprocessError):
        return None
    path = Path(out.stdout.strip()) / "Airship"
    return path if out.returncode == 0 and path.exists() else None


class MenuAuditTests(unittest.TestCase):
    def test_menu_bar_has_no_duplicate_key_equivalents(self):
        exe = binary()
        if exe is None:
            self.skipTest("no built Airship binary")
        with tempfile.TemporaryDirectory(prefix="airship-menu-") as home:
            env = {**os.environ, "HOME": home, "CFFIXED_USER_HOME": home, "AIRSHIP_HOME": home + "/.airship", "AIRSHIP_MOCK": "1", "AIRSHIP_PREVIEW": "1", "AIRSHIP_DUMP_MENU": "1"}
            run = subprocess.run([str(exe)], env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60)
        lines = [line for line in run.stdout.splitlines() if line.strip()]
        duplicates = [line for line in lines if line.startswith("DUPLICATE")]
        self.assertEqual(run.returncode, 0, "\n".join(duplicates) or run.stderr[-2000:])
        self.assertFalse(duplicates, "\n".join(duplicates))
        keyed = {line.split("\t")[0]: line.split("\t")[1] for line in lines if "\t" in line and line.split("\t")[1]}
        self.assertEqual(keyed.get("Edit › Copy Command"), "⇧⌘C")
        self.assertEqual(keyed.get("View › Show Terminal", keyed.get("View › Hide Terminal")), "⌃⌘T")
        self.assertEqual(keyed.get("Needs You › Next"), "⌥⌘J")
        self.assertEqual(keyed.get("Go › Find…"), "⌘F")
        self.assertEqual(keyed.get("Edit › Find Next"), "⌘G")
        self.assertEqual(keyed.get("Edit › Find Previous"), "⇧⌘G")
        self.assertEqual(keyed.get("Edit › Search Conversations…"), "⇧⌘F")
        self.assertEqual(keyed.get("Unit › Details"), "⌘I")
        self.assertEqual(keyed.get("Unit › Open Terminal"), "⌘O")
        self.assertEqual(keyed.get("Unit › Stop"), "⌃⌘.")
        self.assertEqual(keyed.get("Help › Take the Tour"), "⌘T")
        self.assertEqual(keyed.get("View › Appearance › Dark"), "⌃⌘3")
        self.assertEqual(keyed.get("View › Zoom In"), "⌘=")
        self.assertEqual(keyed.get("View › Zoom Out"), "⌘-")
        self.assertEqual(keyed.get("View › Actual Size"), "⌘0")
        self.assertEqual(keyed.get("Go › Focus Composer"), "⇧⌘L")
        self.assertEqual(keyed.get("View › Switch Chat / Terminal"), "⇧⌘J")
        self.assertEqual(keyed.get("Go › Jump to Latest"), "⌥⇧⌘↓")
        self.assertEqual(keyed.get("Go › Earlier History"), "⌥⇧⌘↑")
        self.assertEqual(keyed.get("View › Expand / Collapse Tool"), "⌃⌘L")
        self.assertEqual(keyed.get("Edit › Copy Last Reply"), "⌃⇧⌘C")
        self.assertEqual(keyed.get("Go › Next Session Chip"), "⇧⌘]")
        self.assertEqual(keyed.get("Go › Previous Session Chip"), "⇧⌘[")
        self.assertNotIn("⌥⌘C", keyed.values())
        self.assertNotIn("⌥⌘T", keyed.values())
        self.assertNotIn("⌘J", keyed.values())
        self.assertNotIn("⌘.", keyed.values(), "⌘. is Cancel on macOS and never a menu equivalent")

    def assert_zoom_dispatch(self, screen, prefix="", keys="cmd+=,cmd+shift+=,cmd+-,cmd+0", levels=(1, 2, 1, 0)):
        exe = binary()
        if exe is None:
            self.skipTest("no built Airship binary")
        with self.subTest(screen=screen), tempfile.TemporaryDirectory(prefix="airship-zoom-keys-") as home:
            env = {**os.environ, "HOME": home, "CFFIXED_USER_HOME": home,
                   "AIRSHIP_HOME": home + "/.airship", "AIRSHIP_MOCK": "1", "AIRSHIP_PREVIEW": "1",
                   "AIRSHIP_PREVIEW_SCREEN": screen, "AIRSHIP_PREVIEW_ZOOM": "0", "AIRSHIP_SIZE": "small",
                   "AIRSHIP_KEYS": prefix + keys, "AIRSHIP_DEBUG_KEYS": "1",
                   "AIRSHIP_SNAPSHOT_DELAY": "6", "AIRSHIP_SNAPSHOT": home + "/zoom.png"}
            run = subprocess.run([str(exe)], cwd=APP, env=env, stdin=subprocess.DEVNULL,
                                 capture_output=True, text=True, timeout=30)
            self.assertEqual(run.returncode, 0, run.stderr[-3000:])
            self.assertEqual(re.findall(r"Airship keys: zoom level (-?\d+)", run.stderr),
                             [str(level) for level in levels], run.stderr[-5000:])
            if screen == "chat-terminal":
                self.assertIn("terminal=1", run.stderr, "terminal must actually own focus")
                self.assertEqual(re.findall(r"Airship keys: terminal font ([\d.]+)", run.stderr),
                                 ["13.2", "14.4", "13.2", "12.0"], run.stderr[-5000:])
                self.assertNotIn("configuration rejected", run.stderr.lower())
            if screen in ("chat-working", "chat-browsing"):
                visible = re.findall(r"Airship keys: chat visible (\d+)", run.stderr)
                self.assertTrue(visible and int(visible[-1]) > 0, "zoom left history blank: " + run.stderr[-5000:])
            if screen == "chat-working":
                self.assertIn("field=1", run.stderr, "composer must actually own focus")

    def test_zoom_with_composer_focus(self):
        self.assert_zoom_dispatch("chat-working", "cmd+shift+l,")

    def test_zoom_in_keeps_live_history_visible(self):
        self.assert_zoom_dispatch("chat-working", "cmd+shift+l,", keys="cmd+=,cmd+=,cmd+=,cmd+=", levels=(1, 2, 3, 4))

    def test_zoom_in_keeps_browsed_history_visible(self):
        self.assert_zoom_dispatch("chat-browsing", "cmd+shift+l,", keys="cmd+=,cmd+=,cmd+=,cmd+=", levels=(1, 2, 3, 4))

    def test_zoom_with_conversation_find_focus(self):
        self.assert_zoom_dispatch("chat-find-many")

    def test_zoom_with_terminal_focus(self):
        self.assert_zoom_dispatch("chat-terminal", "cmd+opt+right,")

    def test_zoom_with_sidebar_focus(self):
        self.assert_zoom_dispatch("sidebar-narrow", "cmd+opt+left,")

    def test_zoom_with_sheet_focus(self):
        self.assert_zoom_dispatch("shortcuts", "")

    def test_zoom_with_settings_focus(self):
        self.assert_zoom_dispatch("settings-appearance", "")

    def test_zoom_with_palette_focus(self):
        self.assert_zoom_dispatch("search", "")

    def test_details_keys_and_text_editing_scope(self):
        exe = binary()
        if exe is None:
            self.skipTest("no built Airship binary")
        # Select a unit and focus the list explicitly: bare arrows on Needs You belong to its dialog.
        for keys, opens in [("cmd+2,cmd+opt+left,space", True), ("cmd+2,cmd+opt+left,cmd+i", True),
                            ("cmd+2,cmd+f,cmd+i", False)]:
            with self.subTest(keys=keys), tempfile.TemporaryDirectory(prefix="airship-keys-") as home:
                env = {**os.environ, "HOME": home, "CFFIXED_USER_HOME": home, "AIRSHIP_HOME": home + "/.airship",
                       "AIRSHIP_MOCK": "1", "AIRSHIP_PREVIEW": "1", "AIRSHIP_SIZE": "small",
                       "AIRSHIP_PREVIEW_SCREEN": "main-selected", "AIRSHIP_KEYS": keys,
                       "AIRSHIP_DEBUG_KEYS": "1", "AIRSHIP_SNAPSHOT_DELAY": "5",
                       "AIRSHIP_SNAPSHOT": home + "/details.png"}
                run = subprocess.run([str(exe)], cwd=APP, env=env, stdin=subprocess.DEVNULL,
                                     capture_output=True, text=True, timeout=30)
                self.assertEqual(run.returncode, 0, run.stderr[-2000:])
                opened = [line for line in run.stderr.splitlines() if "Airship keys: details unit:studio:build-auth open" in line]
                self.assertEqual(len(opened), 1 if opens else 0, run.stderr[-4000:])
                if not opens:
                    self.assertIn("field=1", run.stderr, "the filter field must actually own focus")


    def test_answer_keys_match_visible_buttons(self):
        exe = binary()
        if exe is None:
            self.skipTest("no built Airship binary")
        for screen, keys, command, value in [("main", "1", "answer", "Ship it on"),
                                               ("search", "1", "dialog", "1"),
                                               ("search", "cmd+return", "dialog", "1")]:
            with self.subTest(screen=screen, keys=keys), tempfile.TemporaryDirectory(prefix="airship-answer-keys-") as home:
                image = Path(home) / "answer.png"
                env = {**os.environ, "HOME": home, "CFFIXED_USER_HOME": home, "AIRSHIP_HOME": home + "/.airship",
                       "AIRSHIP_MOCK": "1", "AIRSHIP_PREVIEW": "1", "AIRSHIP_PREVIEW_SCREEN": screen,
                       "AIRSHIP_APPEARANCE": "dark", "AIRSHIP_SIZE": "small", "AIRSHIP_KEYS": keys,
                       "AIRSHIP_SNAPSHOT_DELAY": "3", "AIRSHIP_PREVIEW_TRACE": "1", "AIRSHIP_SNAPSHOT": str(image)}
                run = subprocess.run([str(exe)], cwd=APP, env=env, stdin=subprocess.DEVNULL,
                                     capture_output=True, text=True, timeout=15)
                self.assertEqual(run.returncode, 0, run.stderr[-2000:])
                trace = json.loads(image.with_suffix(".json").read_text())
                calls = [c for c in trace["mockCalls"] if c and c[0] in {"answer", "dialog"}]
                self.assertEqual(len(calls), 1)
                self.assertEqual(calls[0][0], command)
                flag = "--text" if command == "answer" else "--choose"
                self.assertEqual(calls[0][calls[0].index(flag) + 1], value)

    def _chat_keys(self, screen, keys, zoom=0):
        exe = binary()
        if exe is None:
            self.skipTest("no built Airship binary")
        with tempfile.TemporaryDirectory(prefix="airship-chat-keys-") as home:
            image = Path(home) / "chat.png"
            env = {**os.environ, "HOME": home, "CFFIXED_USER_HOME": home, "AIRSHIP_HOME": home + "/.airship",
                   "AIRSHIP_MOCK": "1", "AIRSHIP_PREVIEW": "1", "AIRSHIP_PREVIEW_SCREEN": screen,
                   "AIRSHIP_SIZE": "small", "AIRSHIP_KEYS": keys, "AIRSHIP_PREVIEW_TRACE": "1", "AIRSHIP_PREVIEW_ZOOM": str(zoom),
                   "AIRSHIP_DEBUG_KEYS": "1", "AIRSHIP_SNAPSHOT_DELAY": "5", "AIRSHIP_SNAPSHOT": str(image)}
            run = subprocess.run([str(exe)], cwd=APP, env=env, stdin=subprocess.DEVNULL,
                                 capture_output=True, text=True, timeout=20)
            self.assertEqual(run.returncode, 0, run.stderr[-3000:])
            trace = json.loads(image.with_suffix(".json").read_text())
            trace["debugLog"] = run.stderr
            return trace

    def test_pending_launch_error_keeps_the_native_sidebar_in_the_viewport(self):
        trace = self._chat_keys("session-failure", "")
        lists = [view for view in trace["views"] if view["type"] == "SwiftUIOutlineListView"]
        self.assertTrue(lists)
        self.assertGreaterEqual(lists[0]["y"], -1)
        cells = [view for view in trace["views"] if view["type"] == "cell-0"]
        self.assertTrue(cells, "The first navigation row must remain visible")
        self.assertGreaterEqual(cells[0]["y"], 0)
        self.assertLess(cells[0]["y"] + cells[0]["height"], 540)
        self.assertFalse(any(c and c[0] in {"start", "stop", "send"} for c in trace["mockCalls"]))

    def _assert_find_preview_visible_at_zoom_extremes(self, screen):
        for zoom in (-2, 4):
            with self.subTest(screen=screen, zoom=zoom):
                trace = self._chat_keys(screen, "", zoom=zoom)
                visible = re.findall(r"Airship keys: chat visible (\d+)", trace["debugLog"])
                self.assertTrue(visible and int(visible[-1]) > 0, trace["debugLog"][-4000:])

    def test_find_zero_preview_keeps_history_visible_at_zoom_extremes(self):
        self._assert_find_preview_visible_at_zoom_extremes("chat-find-zero")

    def test_find_many_preview_keeps_history_visible_at_zoom_extremes(self):
        self._assert_find_preview_visible_at_zoom_extremes("chat-find-many")

    def test_find_earlier_preview_keeps_history_visible_at_zoom_extremes(self):
        self._assert_find_preview_visible_at_zoom_extremes("chat-find-earlier")

    def test_sidebar_find_remains_sidebar_scoped(self):
        trace = self._chat_keys("chat-long", "cmd+opt+left,cmd+f,t:build,cmd+f")
        self.assertFalse(trace["findOpen"])
        self.assertEqual(trace["filterText"], "")
        self.assertFalse(any(c and c[0] == "search" for c in trace["mockCalls"]))

    def test_find_loaded_feed_does_not_call_search(self):
        trace = self._chat_keys("chat-long", "cmd+f,t:retry,cmd+g")
        self.assertTrue(trace["findOpen"])
        self.assertEqual(trace["findQuery"], "retry")
        self.assertGreater(trace["findCount"], 1)
        self.assertEqual(trace["findSelected"], 1)
        self.assertFalse(any(c and c[0] == "search" for c in trace["mockCalls"]))

    def test_find_keys_yield_to_terminal(self):
        trace = self._chat_keys("chat-terminal", "cmd+f,cmd+g,cmd+shift+g")
        self.assertTrue(trace["terminalMode"])
        self.assertFalse(trace["findOpen"])
        self.assertFalse(trace["historySearchOpen"])
        self.assertFalse(any(c and c[0] == "search" for c in trace["mockCalls"]))

    def test_find_next_yields_to_composer(self):
        trace = self._chat_keys("chat-find-many", "cmd+shift+l,cmd+g")
        self.assertEqual(trace["findSelected"], 0)

    def test_focus_composer_from_terminal(self):
        trace = self._chat_keys("chat-terminal", "cmd+shift+l,t:Draft")
        self.assertFalse(trace["terminalMode"])
        self.assertEqual(trace["chatDraft"], "Draft")
        self.assertFalse(any(c and c[0] in {"start", "stop", "attach"} for c in trace["mockCalls"]))

    def test_chat_command_return_sends_once(self):
        trace = self._chat_keys("chat-long", "cmd+shift+l,t:Draft,cmd+return")
        sends = [c for c in trace["mockCalls"] if c and c[0] == "send"]
        self.assertEqual(len(sends), 1)
        self.assertEqual(sends[0][sends[0].index("--text") + 1], "Draft")
        self.assertEqual(trace["chatDraft"], "")

    def test_chat_digits_type_into_composer(self):
        trace = self._chat_keys("chat-dialog", "cmd+shift+l,1,2")
        self.assertEqual(trace["chatDraft"], "12")
        self.assertFalse(any(c and c[0] == "dialog" and "--choose" in c for c in trace["mockCalls"]))

    def test_chat_history_keys_keep_draft(self):
        trace = self._chat_keys("chat-long", "cmd+shift+l,t:Draft,cmd+opt+shift+up")
        pages = [c for c in trace["mockCalls"] if c and c[0] == "transcript" and "--before" in c]
        self.assertEqual(len(pages), 1)
        self.assertEqual(trace["chatDraft"], "Draft")
        self.assertTrue(trace["chatBrowsing"])

    def test_chat_keys_pass_through_terminal(self):
        trace = self._chat_keys("chat-terminal", "cmd+ctrl+l,cmd+opt+shift+up,cmd+ctrl+.")
        self.assertTrue(trace["terminalMode"])
        self.assertEqual(trace["selectedTool"], "")
        self.assertFalse(any(c and (c[0] in {"send", "stop"} or "--before" in c) for c in trace["mockCalls"]))

    def test_tool_shortcut_selects_loaded_tool(self):
        trace = self._chat_keys("chat-long", "cmd+ctrl+l")
        self.assertTrue(trace["selectedTool"])
        self.assertFalse(any(c and c[0] in {"send", "stop", "start"} for c in trace["mockCalls"]))

    def test_next_previous_unit_from_composer(self):
        trace = self._chat_keys("chat-long", "cmd+shift+l,cmd+opt+down,cmd+opt+up")
        self.assertEqual(trace["terminal"], "build-auth")

    def test_chat_terminal_toggle_round_trip(self):
        trace = self._chat_keys("chat-long", "cmd+shift+j,cmd+shift+j")
        self.assertFalse(trace["terminalMode"])
        self.assertEqual(trace["terminal"], "build-auth")
        self.assertFalse(any(c and c[0] in {"start", "stop", "attach"} for c in trace["mockCalls"]))

    def test_stop_is_immediate_and_dismiss_keeps_composer_draft(self):
        trace = self._chat_keys("chat-long", "cmd+shift+l,t:Draft,cmd+ctrl+.,esc")
        self.assertEqual(trace["chatDraft"], "Draft")
        self.assertEqual(len([c for c in trace["mockCalls"] if c and c[0] == "stop"]), 1)

    def test_stop_undo_from_composer_preserves_draft(self):
        trace = self._chat_keys("chat-long", "cmd+shift+l,t:Draft,cmd+ctrl+.,cmd+z")
        self.assertEqual(trace["chatDraft"], "Draft")
        actions = [c for c in trace["mockCalls"] if c and c[0] in {"stop", "restart"}]
        self.assertEqual([c[0] for c in actions], ["stop", "restart"])
        self.assertEqual(actions[0][1], actions[1][1])
        self.assertEqual(actions[0][actions[0].index("--host") + 1], actions[1][actions[1].index("--host") + 1])

    def test_stop_dismiss_removes_undo(self):
        trace = self._chat_keys("chat-long", "cmd+shift+l,t:Draft,cmd+ctrl+.,esc,cmd+z")
        self.assertEqual(len([c for c in trace["mockCalls"] if c and c[0] == "stop"]), 1)
        self.assertFalse(any(c and c[0] == "restart" for c in trace["mockCalls"]))

    def test_palette_stop_runs_on_first_return(self):
        trace = self._chat_keys("palette-stop", "return")
        self.assertEqual(len([c for c in trace["mockCalls"] if c and c[0] == "stop"]), 1)
        self.assertFalse(trace["paletteOpen"])

    def test_close_to_history_and_undo_use_returned_archive(self):
        trace = self._chat_keys("chat-long", "cmd+delete,cmd+z")
        actions = [c for c in trace["mockCalls"] if c and (c[0] == "close" or c[:2] == ["history", "resume"])]
        self.assertEqual([c[0] for c in actions], ["close", "history"])
        self.assertEqual(actions[1][1:3], ["resume", "h-abcdef123456"])

    def test_close_key_yields_to_composer_text_editing(self):
        trace = self._chat_keys("chat-long", "cmd+shift+l,t:Draft,cmd+delete")
        self.assertFalse(any(c and c[0] == "close" for c in trace["mockCalls"]))

    def test_adjacent_session_chip_choosers(self):
        trace = self._chat_keys("session-fresh", "cmd+shift+],cmd+shift+],cmd+shift+[")
        chips = [line.rsplit(" ", 1)[-1] for line in trace["debugLog"].splitlines() if "Airship keys: session chip " in line]
        self.assertEqual(chips, ["kind", "runtime", "kind"])
        self.assertFalse(any(c and c[0] in {"start", "stop", "send"} for c in trace["mockCalls"]))

    def _assert_tour(self, screen, keys, step, palette):
        exe = binary()
        if exe is None:
            self.skipTest("no built Airship binary")
        with tempfile.TemporaryDirectory(prefix="airship-tour-keys-") as home:
            image = Path(home) / "tour.png"
            env = {**os.environ, "HOME": home, "CFFIXED_USER_HOME": home, "AIRSHIP_HOME": home + "/.airship",
                   "AIRSHIP_MOCK": "1", "AIRSHIP_PREVIEW": "1", "AIRSHIP_PREVIEW_SCREEN": screen,
                   "AIRSHIP_APPEARANCE": "dark", "AIRSHIP_PREVIEW_CONTRAST": "high", "AIRSHIP_SIZE": "small",
                   "AIRSHIP_KEYS": keys, "AIRSHIP_SNAPSHOT_DELAY": "6", "AIRSHIP_PREVIEW_TRACE": "1",
                   "AIRSHIP_SNAPSHOT": str(image)}
            run = subprocess.run([str(exe)], cwd=APP, env=env, stdin=subprocess.DEVNULL,
                                 capture_output=True, text=True, timeout=25)
            self.assertEqual(run.returncode, 0, run.stderr[-2000:])
            trace = json.loads(image.with_suffix(".json").read_text())
            self.assertEqual(trace["tourStep"], step)
            self.assertEqual(trace["paletteOpen"], palette)
            self.assertFalse(any(c and c[0] in {"tour", "start", "lane", "attach", "answer", "send"}
                                 for c in trace["mockCalls"]))
            if step == 5:
                self.assertEqual(trace["settingsTab"], "Appearance")
            if screen == "terminal":
                self.assertEqual(trace["terminal"], "planner")

    def test_tour_shortcut(self):
        self._assert_tour("main", "cmd+t", 0, False)

    def test_tour_next(self):
        self._assert_tour("main", "cmd+t,return,return", 2, True)

    def test_tour_back(self):
        self._assert_tour("main", "cmd+t,return,return,left", 1, False)

    def test_tour_escape(self):
        self._assert_tour("main", "cmd+t,return,return,esc", -1, False)

    def test_tour_from_palette(self):
        self._assert_tour("main", "cmd+k,t:tour,return", 0, False)

    def test_tour_appearance(self):
        self._assert_tour("main", "cmd+t,return,return,return,return,return", 5, False)

    def test_tour_back_from_appearance(self):
        self._assert_tour("main", "cmd+t,return,return,return,return,return,left", 4, False)

    def test_tour_done(self):
        self._assert_tour("main", "cmd+t,return,return,return,return,return,return", -1, False)

    def test_tour_preserves_live_terminal(self):
        self._assert_tour("terminal", "cmd+t,return,return,return", 3, False)


if __name__ == "__main__":
    unittest.main()
