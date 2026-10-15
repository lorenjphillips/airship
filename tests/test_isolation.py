"""Guard the original machine environment across the entire test run."""
import tests
import os
from pathlib import Path
import unittest
import subprocess
import sys

from tests import bootstrap


class TestIsolation(unittest.TestCase):
    def test_original_runtime_and_socket_directories_unchanged(self):
        self.assertEqual(bootstrap.snapshot(), bootstrap.BEFORE)

    def test_environment_is_disposable(self):
        self.assertNotEqual(Path.home(), bootstrap.ORIGINAL_HOME)
        for key in ("HOME", "TMUX_TMPDIR", "AIRSHIP_HOME", "XDG_CONFIG_HOME",
                    "XDG_CACHE_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME",
                    "XDG_RUNTIME_DIR", "CLAUDE_CONFIG_DIR", "CODEX_HOME"):
            self.assertTrue(Path(os.environ[key]).is_relative_to(bootstrap.ROOT), key)
        self.assertNotIn("TMUX", os.environ)
        self.assertNotIn("TMUX_PANE", os.environ)

    def test_guard_refuses_real_writes(self):
        targets = (bootstrap.ORIGINAL_HOME / ".claude" / "airship-test-guard",
                   bootstrap.ORIGINAL_HOME / ".codex" / "models_cache.json",
                   bootstrap.ORIGINAL_SOCKET_DIR / "airship-test-guard")
        for target in targets:
            with self.subTest(target=target.name), self.assertRaises(AssertionError):
                with target.open("w"):
                    pass
        # Check the real global-config policy without attempting to open it.
        with self.assertRaises(AssertionError):
            bootstrap._audit("open", (str(bootstrap.ORIGINAL_HOME / ".claude.json"), "w", os.O_WRONLY))

    def test_guard_refuses_real_socket_access(self):
        with self.assertRaises(AssertionError):
            subprocess.run(["tmux", "-S", str(bootstrap.ORIGINAL_SOCKET_DIR / "airship"),
                            "-N", "list-sessions"], stdin=subprocess.DEVNULL,
                           capture_output=True, timeout=5)

    def test_guard_refuses_native_ssh(self):
        with self.assertRaises(FileNotFoundError):
            subprocess.run(["/usr/bin/ssh", "-V"], stdin=subprocess.DEVNULL,
                           capture_output=True, timeout=5)

    @unittest.skipUnless(bootstrap.NATIVE_SANDBOX, "macOS native file-write sandbox")
    def test_native_subprocess_writes_are_also_guarded(self):
        target = bootstrap.NATIVE_GUARD / "probe"
        result = subprocess.run(["/bin/sh", "-c", 'printf forbidden > "$1"', "sh", str(target)],
                                stdin=subprocess.DEVNULL, capture_output=True, timeout=5)
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(target.exists())

    def test_watchdog_stops_a_hanging_subtest_and_runs_the_next_test(self):
        script = '''import tests, io, signal, time, unittest
timer = signal.setitimer
signal.setitimer = lambda kind, seconds, *rest: timer(kind, min(seconds, .05), *rest)
class Hangs(unittest.TestCase):
    def test_block(self):
        with self.subTest():
            while True: time.sleep(1)
class Finishes(unittest.TestCase):
    def test_ok(self): pass
result = unittest.TextTestRunner(stream=io.StringIO()).run(unittest.TestSuite([Hangs('test_block'), Finishes('test_ok')]))
assert len(result.errors) == 1 and result.testsRun == 3
assert 'per-test watchdog' in result.errors[0][1]
'''
        result = subprocess.run([sys.executable, "-c", script], stdin=subprocess.DEVNULL,
                                capture_output=True, text=True, timeout=5)
        self.assertEqual(result.returncode, 0, result.stderr)


    @unittest.skipUnless(bootstrap.NATIVE_SANDBOX, "macOS native file-write sandbox")
    def test_remote_cli_exception_cannot_admit_shell_redirection(self):
        import shlex
        target = bootstrap.NATIVE_GUARD / "remote-shell-canary"
        command = ".airship/bin/airship --json; printf unsafe > " + shlex.quote(str(target))
        result = subprocess.run(["/bin/sh", "-c", command], cwd=Path.home(),
                                env={**os.environ, "AIRSHIP_E2E_CLUSTER": str(bootstrap.ROOT)},
                                stdin=subprocess.DEVNULL, capture_output=True, timeout=5)
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(target.exists())
