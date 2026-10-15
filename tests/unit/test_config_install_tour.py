"""Real stub-only walkthrough on a throwaway tmux socket and disposable login home."""
import json
import os
from pathlib import Path
import secrets
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


@unittest.skipUnless(shutil.which("tmux"), "tmux is not installed")
class TestTourSmoke(unittest.TestCase):
    def test_stub_walkthrough_delivers_exact_answer_and_cleans_up(self):
        with tempfile.TemporaryDirectory(prefix="airship-tour-") as temporary:
            home = Path(temporary) / ".airship"
            home.mkdir()
            socket = "airship-test-" + secrets.token_hex(8)
            cfg = {"self": "local", "framework": "none", "defaults": {f"{role}_runtime": "stub" for role in ("orchestrator", "lane", "agent")},
                   "hosts": {"local": {"slots": 3}}, "tmux": {"socket": socket, "watch": []}}
            (home / "config.json").write_text(json.dumps(cfg))
            env = {k: v for k, v in os.environ.items() if not k.startswith("AIRSHIP_") and k not in ("TMUX", "TMUX_PANE", "CLAUDE_CONFIG_DIR", "CODEX_HOME")}
            env.update(HOME=temporary, AIRSHIP_HOME=str(home), AIRSHIP_TEST="1", AIRSHIP_TMUX_SOCKET=socket,
                       CLAUDE_CONFIG_DIR=str(Path(temporary) / ".claude"), CODEX_HOME=str(Path(temporary) / ".codex"))
            def run(*args):
                return subprocess.run([sys.executable, "-m", "airship", *args], env=env, cwd=ROOT,
                                      stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=45)
            try:
                result = run("init", "--no-scheduler", "--framework", "none", "--json")
                self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
                result = run("tour", "--runtime", "stub", "--json")
                self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
                final = json.loads(result.stdout.splitlines()[-1])
                self.assertTrue(final["ok"], final)
                self.assertTrue(all(step["ok"] for step in final["data"]["steps"]), final)
                self.assertIn("Continue.  Keep these two spaces.", final["data"]["steps"][-1]["detail"])
                self.assertEqual(final["data"]["kept"], [])
                self.assertFalse(list((home / "state").glob("tour-*.json")))
                self.assertFalse(list((home / "decisions").glob("*.json")))
            finally:
                subprocess.run(["tmux", "-L", socket, "kill-server"], stdin=subprocess.DEVNULL, capture_output=True, timeout=5)
