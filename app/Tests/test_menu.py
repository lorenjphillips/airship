"""The menu bar's conflict audit: `AIRSHIP_DUMP_MENU=1` prints every item with its key and exits non-zero on a
duplicate key equivalent. Runs against the debug binary when one has been built (`swift build`); skips otherwise.
Mock mode starts no CLI, tmux server or agent, and `HOME` is a throwaway directory."""
from tests import bootstrap  # noqa: F401
from pathlib import Path
import os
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
        self.assertEqual(keyed.get("Go › Filter"), "⌘F")
        self.assertEqual(keyed.get("Unit › Details"), "⌘I")
        self.assertEqual(keyed.get("Unit › Open Terminal"), "⌘O")
        self.assertEqual(keyed.get("Unit › Stop"), "⌃⌘.")
        self.assertEqual(keyed.get("Help › Take the Tour"), "⌘T")
        self.assertEqual(keyed.get("View › Appearance › Dark"), "⌃⌘3")
        self.assertNotIn("⌥⌘C", keyed.values())
        self.assertNotIn("⌥⌘T", keyed.values())
        self.assertNotIn("⌘J", keyed.values())
        self.assertNotIn("⌘.", keyed.values(), "⌘. is Cancel on macOS and never a menu equivalent")

    def test_details_keys_and_text_editing_scope(self):
        exe = binary()
        if exe is None:
            self.skipTest("no built Airship binary")
        for keys, opens in [("down,down,space", True), ("down,down,cmd+i", True),
                            ("down,down,cmd+f,cmd+i", False)]:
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


    def test_guided_tour_keyboard_paths_need_no_runtime_actions(self):
        exe = binary()
        if exe is None:
            self.skipTest("no built Airship binary")
        cases = [
            ("main", "cmd+t", 0, False),
            ("main", "cmd+t,return,return", 2, True),
            ("main", "cmd+t,return,return,left", 1, False),
            ("main", "cmd+t,return,return,esc", -1, False),
            ("main", "cmd+k,t:tour,return", 0, False),
            ("main", "cmd+t,return,return,return,return,return", 5, False),
            ("main", "cmd+t,return,return,return,return,return,return", -1, False),
            ("terminal", "cmd+t,return,return,return", 3, False),
        ]
        for screen, keys, step, palette in cases:
            with self.subTest(keys=keys), tempfile.TemporaryDirectory(prefix="airship-tour-keys-") as home:
                image = Path(home) / "tour.png"
                env = {**os.environ, "HOME": home, "CFFIXED_USER_HOME": home, "AIRSHIP_HOME": home + "/.airship",
                       "AIRSHIP_MOCK": "1", "AIRSHIP_PREVIEW": "1", "AIRSHIP_PREVIEW_SCREEN": screen,
                       "AIRSHIP_APPEARANCE": "dark", "AIRSHIP_PREVIEW_CONTRAST": "high", "AIRSHIP_SIZE": "small",
                       "AIRSHIP_KEYS": keys, "AIRSHIP_SNAPSHOT_DELAY": "6", "AIRSHIP_PREVIEW_TRACE": "1",
                       "AIRSHIP_SNAPSHOT": str(image)}
                run = subprocess.run([str(exe)], cwd=APP, env=env, stdin=subprocess.DEVNULL,
                                     capture_output=True, text=True, timeout=30)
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


if __name__ == "__main__":
    unittest.main()
