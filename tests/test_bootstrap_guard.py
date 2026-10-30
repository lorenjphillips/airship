"""The final guard observes integrations, without attributing background writers."""
from pathlib import Path
import tempfile
import os
import subprocess
import json
import socket
import stat
import sys
from types import SimpleNamespace
import unittest
from unittest import mock

from tests import bootstrap


class SnapshotScope(unittest.TestCase):
    def test_global_config_background_writes_do_not_mask_write_protection(self):
        for relative in (".claude.json", ".claude/settings.json"):
            with self.subTest(path=relative):
                self._check_background_config_writes(relative)

    def _check_background_config_writes(self, relative):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            watched = tuple(root / p.relative_to(bootstrap.ORIGINAL_HOME) for p in bootstrap.WATCHED)
            config = root / relative
            config.parent.mkdir(parents=True, exist_ok=True)
            with mock.patch.object(bootstrap, "WATCHED", watched), \
                    mock.patch.object(bootstrap, "ORIGINAL_SOCKET_DIR", root / "tmux"):
                before = bootstrap.snapshot()
                config.write_text('{"counter": 1}')
                self.assertEqual(bootstrap.snapshot(), before)
                config.write_text('{"counter": 2}')
                config.chmod(0o600)
                os.utime(config, ns=(1_000_000_000, 1_000_000_000))
                self.assertEqual(bootstrap.snapshot(), before)
            # Independent changes are ignored; attempted test writes still fail
            # before open() can truncate a config. No real config is read.
            protected = root / ".claude" if relative.startswith(".claude/") else config
            with mock.patch.object(bootstrap, "PROTECTED", (protected,)):
                with self.assertRaises(AssertionError):
                    config.write_text("forbidden")
                with self.assertRaises(AssertionError):
                    config.chmod(0o644)
            self.assertEqual(config.read_text(), '{"counter": 2}')

    def test_socket_metadata_changes_do_not_affect_snapshot(self):
        with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
            root = Path(tmp)
            path = root / "airship"
            with socket.socket(socket.AF_UNIX) as server:
                server.bind(str(path))
                with mock.patch.object(bootstrap, "WATCHED", ()), \
                        mock.patch.object(bootstrap, "ORIGINAL_SOCKET_DIR", root):
                    before = bootstrap.snapshot()
                    metadata = path.lstat()
                    path.chmod(0o700)
                    os.utime(path, ns=(1_000_000_000, 1_000_000_000))
                    self.assertEqual(bootstrap.snapshot(), before)
                    # Simulate size changes too, regardless of platform behavior.
                    changed = SimpleNamespace(st_mode=stat.S_IFSOCK | 0o777,
                                              st_ino=metadata.st_ino,
                                              st_size=metadata.st_size + 1,
                                              st_mtime_ns=metadata.st_mtime_ns + 1)
                    with mock.patch.object(Path, "lstat", return_value=changed):
                        self.assertEqual(bootstrap.snapshot(), before)
                with mock.patch.object(bootstrap, "PROTECTED", (root.resolve(),)):
                    with self.assertRaises(AssertionError):
                        path.chmod(0o600)

    def test_socket_removal_replacement_and_type_changes_are_detected(self):
        with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
            root = Path(tmp)
            path = root / "airship"
            with socket.socket(socket.AF_UNIX) as server, \
                    socket.socket(socket.AF_UNIX) as replacement, \
                    mock.patch.object(bootstrap, "WATCHED", ()), \
                    mock.patch.object(bootstrap, "ORIGINAL_SOCKET_DIR", root):
                server.bind(str(path))
                before = bootstrap.snapshot()
                replacement_path = root / "replacement"
                replacement.bind(str(replacement_path))
                path.unlink()
                self.assertNotEqual(bootstrap.snapshot(), before)
                replacement_path.rename(path)
                self.assertNotEqual(bootstrap.snapshot(), before)
                path.unlink()
                path.touch()
                self.assertNotEqual(bootstrap.snapshot(), before)

    def test_unrelated_journals_and_sync_do_not_affect_snapshot(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            skills = root / ".claude/skills"
            skills.mkdir(parents=True)
            sockets = root / "tmux"
            sockets.mkdir()
            with mock.patch.object(bootstrap, "WATCHED", (skills / "airship",)), mock.patch.object(bootstrap, "ORIGINAL_SOCKET_DIR", sockets):
                before = bootstrap.snapshot()
                (root / ".claude/git-synced").mkdir()
                (root / ".claude/git-synced/config").write_text("updated")
                (skills / "synced").mkdir()
                (skills / "synced/manifest.json").write_text("background sync")
                (sockets / "unrelated").touch()
                self.assertEqual(bootstrap.snapshot(), before)
                (skills / "airship").write_text("modified")
                self.assertNotEqual(bootstrap.snapshot(), before)

    def test_new_and_removed_airship_sockets_are_detected(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with mock.patch.object(bootstrap, "WATCHED", ()), mock.patch.object(bootstrap, "ORIGINAL_SOCKET_DIR", root):
                before = bootstrap.snapshot()
                for name in ("airship", "airship-custom", "airship-test"):
                    with self.subTest(name=name):
                        socket = root / name
                        socket.touch()
                        self.assertNotEqual(bootstrap.snapshot(), before)
                        socket.unlink()
                        self.assertEqual(bootstrap.snapshot(), before)

    def test_independent_test_socket_lifecycle_does_not_affect_snapshot(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            socket = root / "airship-test-0123456789abcdef"
            with mock.patch.object(bootstrap, "WATCHED", ()), \
                    mock.patch.object(bootstrap, "ORIGINAL_SOCKET_DIR", root):
                before = bootstrap.snapshot()
                socket.touch()
                self.assertEqual(bootstrap.snapshot(), before)
                socket.write_text("changed metadata")
                self.assertEqual(bootstrap.snapshot(), before)
                socket.unlink()
                self.assertEqual(bootstrap.snapshot(), before)
            # Snapshot exclusion never authorizes access to another test's server.
            with mock.patch.object(bootstrap, "PROTECTED", (root.resolve(),)):
                with self.assertRaises(AssertionError):
                    socket.touch()
                with self.assertRaises(AssertionError):
                    bootstrap._audit("subprocess.Popen", ("tmux",
                        ["tmux", "-S", str(socket), "-N", "list-sessions"], None, {}))


class NativeCommandGuard(unittest.TestCase):
    def test_capture_start_line_is_not_a_socket_override(self):
        with tempfile.TemporaryDirectory() as tmp:
            env = {**os.environ, "TMUX_TMPDIR": tmp}
            bootstrap._audit("subprocess.Popen", ("tmux", ["tmux", "-L", "probe", "capture-pane", "-S", "-2"], None, env))
            # Ambiguous global selectors must not hide a protected socket.
            protected = str(bootstrap.PROTECTED[0] / "socket")
            with self.assertRaises(AssertionError):
                bootstrap._audit("subprocess.Popen", ("tmux", ["tmux", "-S", protected, "-L", "probe", "capture-pane", "-S", "-2"], None, env))

    def test_child_guard_accepts_capture_line_flag(self):
        with tempfile.TemporaryDirectory() as tmp:
            fake = Path(tmp) / "tmux"
            fake.write_text("#!/bin/sh\nexit 0\n")
            fake.chmod(0o700)
            code = "import subprocess,sys; subprocess.run([sys.argv[1], '-L', 'probe', 'capture-pane', '-S', '-2'], check=True)"
            result = subprocess.run([sys.executable, "-c", code, str(fake)], stdin=subprocess.DEVNULL,
                                    capture_output=True, text=True, timeout=5)
            self.assertEqual(result.returncode, 0, result.stderr)

    def test_fd_relative_mutations_use_the_directory_instead_of_cwd(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            safe, protected = root / "safe", root / "protected"
            safe.mkdir()
            protected.mkdir()
            safe_fd = os.open(safe, os.O_RDONLY)
            protected_fd = os.open(protected, os.O_RDONLY)
            self.addCleanup(os.close, safe_fd)
            self.addCleanup(os.close, protected_fd)
            with mock.patch.object(bootstrap, "PROTECTED", (protected,)):
                for event, tail in (("os.remove", ()), ("os.rmdir", ()),
                                    ("os.mkdir", (0o700,)), ("os.chmod", (0o700,)),
                                    ("os.utime", (None, None))):
                    with self.subTest(event=event):
                        bootstrap._audit(event, ("child", *tail, safe_fd))
                        with self.assertRaises(AssertionError):
                            bootstrap._audit(event, ("child", *tail, protected_fd))
                for event in ("os.rename", "os.link"):
                    with self.subTest(event=event):
                        bootstrap._audit(event, ("child", "other", safe_fd, safe_fd))
                        for fds in ((protected_fd, safe_fd), (safe_fd, protected_fd)):
                            with self.assertRaises(AssertionError):
                                bootstrap._audit(event, ("child", "other", *fds))
                # A protected cwd must not turn disposable fd-relative cleanup
                # into an attempted mutation of the checkout.
                with mock.patch.object(bootstrap, "PROTECTED", (Path.cwd().resolve(),)):
                    bootstrap._audit("os.rmdir", ("child", safe_fd))
                    bootstrap._audit("os.symlink", ("relative-target", str(safe / "link"), -1))
                with self.assertRaises(AssertionError):
                    bootstrap._audit("os.symlink", ("relative-target", str(protected / "link"), -1))

    def test_child_cleanup_and_symlink_text_ignore_protected_cwd(self):
        # The generated child guard must apply the same path rules as bootstrap.
        script = '''import os, pathlib, tempfile
with tempfile.TemporaryDirectory() as tmp:
    root = pathlib.Path(tmp)
    fd = os.open(root, os.O_RDONLY)
    try:
        os.mkdir("child", dir_fd=fd)
        os.rmdir("child", dir_fd=fd)
        os.symlink("relative-target", root / "link")
    finally:
        os.close(fd)
'''
        result = subprocess.run([sys.executable, "-c", script],
                                cwd=Path(__file__).resolve().parents[1],
                                stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=5)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_cli_refuses_service_install_even_without_python_audit_hooks(self):
        # -I bypasses sitecustomize: the application guard must refuse BEFORE
        # writing definitions or calling any native manager, on either platform.
        repo = Path(__file__).resolve().parents[1]
        code = "import sys; sys.path.insert(0, sys.argv.pop(1)); from airship.cli.main import main; sys.exit(main(sys.argv[1:]))"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            env = {**os.environ, "HOME": str(root), "AIRSHIP_HOME": str(root / ".airship"),
                   "AIRSHIP_TMUX_SOCKET": "airship-guard-test", "TMUX_TMPDIR": str(root),
                   "TMUX": "", "TMUX_PANE": "",
                   "AIRSHIP_TEST": "0", "AIRSHIP_TEST_NO_SERVICES": "1"}
            for argv in (["init", "--scheduler"], ["server", "rehost", "launchd"],
                         ["server", "rehost", "systemd"], ["server", "rehost", "app"]):
                with self.subTest(argv=argv):
                    cp = subprocess.run([sys.executable, "-I", "-c", code, str(repo), *argv, "--json"],
                                        env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=10)
                    self.assertEqual(cp.returncode, 6, cp.stderr)
                    error = json.loads(cp.stdout)["error"]
                    self.assertEqual(error["code"], "requirement_missing")
                    self.assertIn("test mode", error["message"])
            self.assertFalse((root / ".airship/install.json").exists())
            self.assertFalse((root / "Library/LaunchAgents").exists())
            self.assertFalse((root / ".config/systemd/user").exists())

    def test_scheduler_backends_refuse_before_writes_or_subprocesses(self):
        from airship import errors, util
        from airship.host import scheduler
        # A mock util.run is a trap, not an injected util runner.
        with mock.patch.object(util, "run", side_effect=AssertionError("native manager reached")):
            for kind in scheduler.BACKENDS:
                with self.subTest(kind=kind), mock.patch.object(scheduler, "backend", return_value=kind):
                    with self.assertRaises(errors.AirshipError) as caught:
                        scheduler.install({60: ["/bin/airship", "tick"]})
                    self.assertEqual(caught.exception.code, "requirement_missing")

    def test_real_service_mutation_is_refused(self):
        # Refused before execution, including on systems without launchctl.
        with self.assertRaises(FileNotFoundError):
            subprocess.run(["/bin/launchctl", "bootstrap", "gui/test", "missing"],
                           stdin=subprocess.DEVNULL, capture_output=True, timeout=2)

    def test_disposable_scheduler_fake_is_allowed(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "launchctl"
            path.write_text("#!/bin/sh\nexit 0\n")
            path.chmod(0o700)
            cp = subprocess.run([str(path), "bootstrap", "fake", "missing"],
                                stdin=subprocess.DEVNULL, capture_output=True, timeout=5)
            self.assertEqual(cp.returncode, 0, cp.stderr)
