"""Process-wide isolation and a watchdog, installed before application imports.

Discovery with either ``-s tests`` or ``-s tests -t .`` uses this same bootstrap.
Only disposable sockets may be used; cleanup also covers detached server helpers.
"""
from __future__ import annotations

import atexit
import faulthandler
import fcntl
import json
import os
from pathlib import Path
import shutil
import shlex
import signal
import stat
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ORIGINAL_HOME = Path.home().resolve()
_in_native_sandbox = os.environ.get("TEST_NATIVE_SANDBOX_ACTIVE") == "1"
ORIGINAL_SOCKET_DIR = (Path(os.environ.get("TMUX_TMPDIR") or "/tmp") /
                       f"tmux-{os.getuid()}").resolve()
PROTECTED = tuple(p.resolve() for p in (ORIGINAL_HOME / ".claude", ORIGINAL_HOME / ".codex",
             ORIGINAL_HOME / ".claude.json", ORIGINAL_HOME / ".airship", ORIGINAL_HOME / "Applications",
             ORIGINAL_HOME / "Library/LaunchAgents", ORIGINAL_SOCKET_DIR))
_native_runtime_paths = {str(Path(p).resolve()) for name in ("ssh", "claude", "codex", "gh", "launchctl", "osascript", "open", "notify-send", "systemctl", "crontab", "pmset", "fdesetup", "defaults", "security")
                         if (p := shutil.which(name))}

# Compare only integration paths airship owns. Runtime journals, caches and
# configuration-sync directories can change independently of the test suite.
# The audit/native guards still reject test writes anywhere in the real roots.
# Runtime CLIs also replace their global config while running. Its metadata
# cannot identify a test write; keep it write-protected without reading it or
# treating an independent writer as an airship integration change.
# This includes ~/.claude/settings.json: airship never writes it, but live
# runtime processes do. The whole real ~/.claude tree stays write-protected.
WATCHED = (ORIGINAL_HOME / ".claude" / "skills" / "airship",
           ORIGINAL_HOME / ".claude" / "plugins" / "airship",
           ORIGINAL_HOME / ".codex" / "skills" / "airship")


def snapshot():
    """Metadata of integration paths and airship sockets; no private contents."""
    result = {}
    def visit(p):
        try:
            s = p.lstat()
        except FileNotFoundError:
            result[str(p)] = None
            return
        if p.parent == ORIGINAL_SOCKET_DIR and stat.S_ISSOCK(s.st_mode):
            # tmux changes socket permissions and timestamps as clients attach
            # and detach. Only creation, removal or replacement is evidence here;
            # the directory remains protected by the audit/native write guards.
            result[str(p)] = (stat.S_IFMT(s.st_mode), s.st_ino)
        else:
            result[str(p)] = (s.st_mode, s.st_ino, s.st_size, s.st_mtime_ns)
        if stat.S_ISDIR(s.st_mode):
            for child in sorted(p.iterdir()):
                visit(child)
    for p in WATCHED:
        visit(p)
    if ORIGINAL_SOCKET_DIR.is_dir():
        for p in sorted(ORIGINAL_SOCKET_DIR.glob("airship*")):
            # ASSUMED(airship-test-* names belong to independent disposable test servers.)
            # Their lifecycle is not evidence of a write by this suite. Access
            # to the entire original socket directory stays audit/native guarded.
            if p.name.startswith("airship-test-"):
                continue
            visit(p)
    return result


BEFORE = snapshot()
_temporary = tempfile.TemporaryDirectory(prefix="as-tests-", dir="/tmp")
ROOT = Path(_temporary.name)
_e2e_env = {k: v for k, v in os.environ.items() if k.startswith("AIRSHIP_E2E_")}
for key in list(os.environ):
    if key.startswith("AIRSHIP_") or key.startswith("XDG_") or key in (
            "TMUX", "TMUX_PANE", "CLAUDE_CONFIG_DIR", "CODEX_HOME", "ZDOTDIR", "BASH_ENV", "ENV",
            "ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "OPENAI_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN",
            "SSH_AUTH_SOCK", "SSH_CLIENT", "SSH_CONNECTION", "SSH_TTY"):
        os.environ.pop(key)
for key, relative in {
    "HOME": "home", "TMUX_TMPDIR": "tmux", "AIRSHIP_HOME": "home/.airship",
    "XDG_CONFIG_HOME": "home/.config", "XDG_CACHE_HOME": "home/.cache",
    "XDG_DATA_HOME": "home/.local/share", "XDG_STATE_HOME": "home/.local/state",
    "XDG_RUNTIME_DIR": "run", "CLAUDE_CONFIG_DIR": "home/.claude",
    "CODEX_HOME": "home/.codex",
    "XDG_CONFIG_DIRS": "config", "XDG_DATA_DIRS": "data",
}.items():
    p = ROOT / relative
    p.mkdir(parents=True, exist_ok=True, mode=0o700)
    os.environ[key] = str(p)
os.environ.update(AIRSHIP_TEST="1", AIRSHIP_TEST_NO_SERVICES="1",
                  GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
os.environ.update(_e2e_env)

# Subprocesses running the CLI do not inherit Python audit hooks. These sentinels
# ensure capability probes cannot invoke an installed agent or an actual ssh.
_bin = ROOT / "bin"
_bin.mkdir()
for name in ("claude", "codex", "ssh", "gh"):
    p = _bin / name
    p.write_text("#!/bin/sh\nexit 127\n")
    p.chmod(0o700)
os.environ["PATH"] = str(_bin) + os.pathsep + os.environ.get("PATH", "")
os.environ["GIT_SSH_COMMAND"] = str(_bin / "ssh")

# Native executables are blocked in child Python CLI processes too, even after
# platform.setup_env prepends Homebrew to PATH. No application code is patched.
_site = ROOT / "python"
_site.mkdir()
NATIVE_GUARD = ROOT / "native-guard"
NATIVE_GUARD.mkdir()
NATIVE_SANDBOX = "/usr/bin/sandbox-exec" if Path("/usr/bin/sandbox-exec").is_file() else None
_native_profile = "(version 1)(allow default)" + "".join(
    "(deny file-write* (subpath " + json.dumps(str(p.resolve())) + "))"
    for p in (*PROTECTED, NATIVE_GUARD))
_native_profile += "".join("(deny process-exec (literal " + json.dumps(p) + "))"
                           for p in sorted(_native_runtime_paths))
(_site / "sitecustomize.py").write_text('''import fcntl, os, pathlib, shlex, shutil, subprocess, sys, tempfile
protected = [pathlib.Path(p) for p in PROTECTED_PATHS]
native_sandbox_active = os.environ.get("TEST_NATIVE_SANDBOX_ACTIVE") == "1"
original_popen = subprocess.Popen
def isolated_popen(*args, **kwargs):
    env = dict(kwargs.get("env") if kwargs.get("env") is not None else os.environ)
    env["AIRSHIP_TEST_NO_SERVICES"] = "1"
    env["GIT_SSH_COMMAND"] = SSH_SENTINEL
    if native_sandbox_active:
        env["TEST_NATIVE_SANDBOX_ACTIVE"] = "1"
    if SANDBOX_BINARY and not native_sandbox_active:
        native = args[0] if args else kwargs.get("args")
        if kwargs.get("shell"):
            native = [kwargs.pop("executable", None) or "/bin/sh", "-c", native] if isinstance(native, str) else ["/bin/sh", "-c", *native]
            kwargs["shell"] = False
        if isinstance(native, (list, tuple)):
            guard("subprocess.Popen", (native[0], native, kwargs.get("cwd"), env))
            name = pathlib.Path(native[0]).name
            # Python has the audit guard. Process inspectors need the host's
            # process visibility; sandboxing them hides sibling pane argv.
            executable = shutil.which(native[0], path=env.get("PATH"))
            audited_remote = False
            if name == "sh" and native[1:2] == ["-c"]:
                try:
                    words = shlex.split(native[2])
                    prefixes = []
                    while words and "=" in words[0] and words[0].split("=", 1)[0] in ("AIRSHIP_FORWARDED", "AIRSHIP_CALLER", "AIRSHIP_CLIENT"):
                        key, _, value = words.pop(0).partition("=")
                        prefixes.append(key + "=" + shlex.quote(value))
                    canonical = " ".join(prefixes + [shlex.quote(word) for word in words])
                    audited_remote = bool(env.get("AIRSHIP_E2E_CLUSTER") and words and
                                          words[0] == ".airship/bin/airship" and canonical == native[2])
                except ValueError:
                    pass
            cluster = env.get("AIRSHIP_E2E_CLUSTER")
            audited_shim = bool(cluster and executable and pathlib.Path(executable).resolve() == (pathlib.Path(cluster) / "bin/ssh").resolve())
            wrap = bool(executable) and not (name.lower().startswith("python") or name in ("airship", "ps", "lsof") or audited_remote or audited_shim)
            if wrap:
                env["TEST_NATIVE_SANDBOX_ACTIVE"] = "1"
            wrapped = [SANDBOX_BINARY, "-p", SANDBOX_PROFILE, *native] if wrap else native
            if args:
                args = (wrapped, *args[1:])
            else:
                kwargs["args"] = wrapped
    kwargs["env"] = env
    return original_popen(*args, **kwargs)
subprocess.Popen = isolated_popen
def guard(event, args):
    if event == "subprocess.Popen":
        name = pathlib.Path(args[0]).name
        if name in ("osascript", "open", "notify-send", "systemctl", "crontab", "pmset", "fdesetup", "defaults", "security") or (name == "launchctl" and any(v in args[1] for v in ("bootstrap", "bootout", "kickstart", "load", "unload"))):
            env = args[3] if args[3] is not None else os.environ
            exe = pathlib.Path(shutil.which(args[0], path=env.get("PATH")) or args[0]).resolve()
            if not any(exe.is_relative_to(pathlib.Path(p).resolve()) for p in ("/tmp", tempfile.gettempdir())):
                raise FileNotFoundError("tests require simulated services, notifications and power probes")
        if name == "tmux" and "-V" not in args[1]:
            argv, env = args[1], args[3] if args[3] is not None else os.environ
            # Socket selectors are global options. capture-pane's -S is a line index.
            selectors = []
            i = 1
            while i < len(argv) and str(argv[i]).startswith("-"):
                flag = argv[i]
                if flag in ("-L", "-S", "-f", "-c", "-T"):
                    if i + 1 >= len(argv):
                        raise AssertionError("missing tmux option value")
                    if flag in ("-L", "-S"):
                        selectors.append((flag, argv[i + 1]))
                    i += 2
                else:
                    i += 1
            if len(selectors) != 1:
                raise AssertionError("tests must select one explicit disposable tmux socket")
            flag, value = selectors[0]
            socket = (pathlib.Path(value) if flag == "-S" else
                      pathlib.Path(env.get("TMUX_TMPDIR") or "/tmp") / ("tmux-" + str(os.getuid())) / value).resolve()
            if any(socket == root or root in socket.parents for root in protected):
                raise AssertionError("child attempted to use a real tmux socket")
    if event == "subprocess.Popen" and pathlib.Path(args[0]).name in ("claude", "codex", "ssh", "gh"):
        env = args[3] if args[3] is not None else os.environ
        exe = pathlib.Path(shutil.which(args[0], path=env.get("PATH")) or args[0]).resolve()
        if not any(exe.is_relative_to(pathlib.Path(p).resolve()) for p in ("/tmp", tempfile.gettempdir())):
            raise FileNotFoundError("tests require a fake runtime or transport")
    if event == "open":
        p, mode, flags = args
        if isinstance(p, (str, bytes)) and flags & (os.O_WRONLY | os.O_RDWR | os.O_CREAT | os.O_TRUNC):
            p = pathlib.Path(os.fsdecode(p)).resolve()
            if any(p == root or root in p.parents for root in protected):
                raise AssertionError("child attempted a real runtime write")
    if event in ("os.mkdir", "os.remove", "os.rmdir", "os.chmod", "os.utime", "os.rename", "os.symlink", "os.link"):
        if event in ("os.rename", "os.link"):
            mutations = zip(args[:2], args[2:4])
        elif event == "os.symlink":
            mutations = [(args[1], args[2])]
        else:
            fd_index = 3 if event == "os.utime" else 2 if event in ("os.mkdir", "os.chmod") else 1
            mutations = [(args[0], args[fd_index])]
        for value, dir_fd in mutations:
            if isinstance(value, (str, bytes)):
                p = pathlib.Path(os.fsdecode(value))
                if not p.is_absolute() and dir_fd is not None and dir_fd != -1:
                    if sys.platform == "darwin":
                        parent = os.fsdecode(fcntl.fcntl(dir_fd, fcntl.F_GETPATH, bytes(1024)).split(bytes(1), 1)[0])
                    else:
                        parent = os.readlink(f"/proc/self/fd/{dir_fd}")
                    p = pathlib.Path(parent) / p
                p = p.resolve()
                if any(p == root or root in p.parents for root in protected):
                    raise AssertionError("child attempted a real runtime mutation")
sys.addaudithook(guard)
'''.replace("PROTECTED_PATHS", repr(list(map(str, PROTECTED)))).replace("SSH_SENTINEL", repr(str(_bin / "ssh")))
   .replace("SANDBOX_BINARY", repr(NATIVE_SANDBOX)).replace("SANDBOX_PROFILE", repr(_native_profile)))
os.environ["AIRSHIP_TEST_PROTECTED"] = os.pathsep.join(map(str, PROTECTED))
os.environ["PYTHONPATH"] = str(_site) + os.pathsep + os.environ.get("PYTHONPATH", "")
_safe_env = {k: os.environ[k] for k in ("HOME", "TMUX_TMPDIR", "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_RUNTIME_DIR",
    "XDG_CONFIG_DIRS", "XDG_DATA_DIRS",
    "CLAUDE_CONFIG_DIR", "CODEX_HOME", "PATH", "PYTHONPATH", "AIRSHIP_TEST_PROTECTED",
    "AIRSHIP_TEST_NO_SERVICES")}
_patch_dict = mock._patch_dict._patch_dict


def _isolated_patch_dict(self):
    _patch_dict(self)
    if self.in_dict is os.environ:
        if "HOME" in self.values:
            root = Path(os.environ["HOME"])
            for key, rel in (("CLAUDE_CONFIG_DIR", ".claude"), ("CODEX_HOME", ".codex")):
                if key not in self.values:
                    os.environ[key] = str(root / rel)
        for key, value in _safe_env.items():
            os.environ.setdefault(key, value)
        os.environ["AIRSHIP_TEST_NO_SERVICES"] = "1"


mock._patch_dict._patch_dict = _isolated_patch_dict
_tmux = shutil.which("tmux")
_sockets = set()


def _protected(path, dir_fd=None):
    if not isinstance(path, (str, bytes, os.PathLike)):
        return False
    p = Path(os.fsdecode(path))
    if not p.is_absolute() and dir_fd is not None and dir_fd != -1:
        # shutil's fd-relative cleanup must be checked against its directory,
        # rather than the checkout's cwd (which can itself be protected).
        if sys.platform == "darwin":
            parent = os.fsdecode(fcntl.fcntl(dir_fd, fcntl.F_GETPATH, b"\0" * 1024).split(b"\0", 1)[0])
        else:
            parent = os.readlink(f"/proc/self/fd/{dir_fd}")
        p = Path(parent) / p
    p = p.resolve()
    return any(p == root or root in p.parents for root in PROTECTED)


def _audit(event, args):
    if event == "open":
        p, mode, flags = args
        if ((isinstance(mode, str) and any(c in mode for c in "wax+")) or
                (flags & (os.O_WRONLY | os.O_RDWR | os.O_CREAT | os.O_TRUNC))):
            if _protected(p):
                raise AssertionError("test attempted to write a real runtime or socket directory")
    elif event in ("os.mkdir", "os.remove", "os.rmdir", "os.chmod", "os.utime",
                   "os.rename", "os.symlink", "os.link"):
        if event in ("os.rename", "os.link"):
            mutations = zip(args[:2], args[2:4])
        elif event == "os.symlink":
            # The source is link text, not a path being mutated in cwd.
            mutations = [(args[1], args[2])]
        else:
            fd_index = 3 if event == "os.utime" else 2 if event in ("os.mkdir", "os.chmod") else 1
            mutations = [(args[0], args[fd_index])]
        if any(_protected(p, fd) for p, fd in mutations):
            raise AssertionError("test attempted to modify a real runtime or socket directory")
    elif event == "subprocess.Popen":
        executable, argv, cwd, env = args
        name = Path(executable).name
        if name in ("osascript", "open", "notify-send", "systemctl", "crontab", "pmset", "fdesetup", "defaults", "security") or (name == "launchctl" and any(v in argv for v in ("bootstrap", "bootout", "kickstart", "load", "unload"))):
            environment = env if env is not None else os.environ
            exe = Path(shutil.which(executable, path=environment.get("PATH")) or executable).resolve()
            if not any(exe.is_relative_to(Path(p).resolve()) for p in ("/tmp", tempfile.gettempdir())):
                raise FileNotFoundError("tests require simulated services, notifications and power probes")
        if name in ("ssh", "claude", "codex", "gh"):
            environment = env if env is not None else os.environ
            exe = Path(shutil.which(executable, path=environment.get("PATH")) or executable).resolve()
            if not any(exe.is_relative_to(Path(p).resolve()) for p in ("/tmp", tempfile.gettempdir())):
                raise FileNotFoundError("tests must use a fake transport/runtime")
        if name == "tmux" and "-V" not in argv:
            # Socket selectors are global options. capture-pane's -S is a line index.
            selectors = []
            i = 1
            while i < len(argv) and str(argv[i]).startswith("-"):
                flag = argv[i]
                if flag in ("-L", "-S", "-f", "-c", "-T"):
                    if i + 1 >= len(argv):
                        raise AssertionError("missing tmux option value")
                    if flag in ("-L", "-S"):
                        selectors.append((flag, argv[i + 1]))
                    i += 2
                else:
                    i += 1
            if len(selectors) != 1:
                raise AssertionError("tests must select one explicit disposable tmux socket")
            flag, value = selectors[0]
            environment = env if env is not None else os.environ
            p = (Path(value) if flag == "-S" else
                 Path(environment.get("TMUX_TMPDIR") or "/tmp") / f"tmux-{os.getuid()}" / value).resolve()
            if _protected(p):
                raise AssertionError("test attempted to use a real tmux socket")
            _sockets.add(p)


sys.addaudithook(_audit)

_popen = subprocess.Popen


def _isolated_popen(*args, **kwargs):
    # Git's native subprocesses cannot see Python's audit hook. Even an explicit
    # production GIT_SSH_COMMAND is replaced before Popen constructs its env.
    env = dict(kwargs.get("env") if kwargs.get("env") is not None else os.environ)
    env["GIT_SSH_COMMAND"] = str(_bin / "ssh")
    env["AIRSHIP_TEST_NO_SERVICES"] = "1"
    if _in_native_sandbox:
        env["TEST_NATIVE_SANDBOX_ACTIVE"] = "1"
    if NATIVE_SANDBOX and not _in_native_sandbox:
        native = args[0] if args else kwargs.get("args")
        if kwargs.get("shell"):
            native = [kwargs.pop("executable", None) or "/bin/sh", "-c", native] if isinstance(native, str) else ["/bin/sh", "-c", *native]
            kwargs["shell"] = False
        if isinstance(native, (list, tuple)):
            _audit("subprocess.Popen", (native[0], native, kwargs.get("cwd"), env))
            name = Path(native[0]).name
            executable = shutil.which(native[0], path=env.get("PATH"))
            audited_remote = False
            if name == "sh" and native[1:2] == ["-c"]:
                try:
                    words = shlex.split(native[2])
                    prefixes = []
                    while words and "=" in words[0] and words[0].split("=", 1)[0] in ("AIRSHIP_FORWARDED", "AIRSHIP_CALLER", "AIRSHIP_CLIENT"):
                        key, _, value = words.pop(0).partition("=")
                        prefixes.append(key + "=" + shlex.quote(value))
                    canonical = " ".join(prefixes + [shlex.quote(word) for word in words])
                    audited_remote = bool(env.get("AIRSHIP_E2E_CLUSTER") and words and
                                          words[0] == ".airship/bin/airship" and canonical == native[2])
                except ValueError:
                    pass
            cluster = env.get("AIRSHIP_E2E_CLUSTER")
            audited_shim = bool(cluster and executable and Path(executable).resolve() == (Path(cluster) / "bin/ssh").resolve())
            wrap = bool(executable) and not (name.lower().startswith("python") or name in ("airship", "ps", "lsof") or audited_remote or audited_shim)
            if wrap:
                env["TEST_NATIVE_SANDBOX_ACTIVE"] = "1"
            wrapped = [NATIVE_SANDBOX, "-p", _native_profile, *native] if wrap else native
            if args:
                args = (wrapped, *args[1:])
            else:
                kwargs["args"] = wrapped
    kwargs["env"] = env
    return _popen(*args, **kwargs)


subprocess.Popen = _isolated_popen


def cleanup_servers():
    sockets = set(_sockets)
    for p in (ROOT / "tmux").rglob("*"):
        try:
            if stat.S_ISSOCK(p.lstat().st_mode):
                sockets.add(p)
        except FileNotFoundError:
            pass
    if _tmux:
        for p in sockets:
            subprocess.run([_tmux, "-S", str(p), "-N", "kill-server"],
                           stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                           stderr=subprocess.DEVNULL, timeout=5)
    _sockets.clear()


class TestTimeout(KeyboardInterrupt):
    """Cannot be swallowed by production code's ordinary exception handlers."""


_run = unittest.TestCase.run
_tear_down = unittest.TestCase._callTearDown
_diagnostics = sys.__stderr__


def _isolated_tear_down(self):
    cleanup_servers()  # Before a fixture removes the directory containing its socket.
    _tear_down(self)


def _guarded_run(self, result=None):
    result = result if result is not None else self.defaultTestResult()
    seconds = getattr(self, "watchdog_seconds", 30)
    def timeout(signum, frame):
        raise TestTimeout(f"{self.id()} exceeded the {seconds} second per-test watchdog")
    previous = signal.signal(signal.SIGALRM, timeout)
    faulthandler.dump_traceback_later(seconds - 1, file=_diagnostics)
    signal.setitimer(signal.ITIMER_REAL, seconds)
    try:
        try:
            _run(self, result)
        except TestTimeout:
            result.addError(self, sys.exc_info())
            try:
                self._callTearDown()
            except Exception:
                result.addError(self, sys.exc_info())
            finally:
                self.doCleanups()
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        faulthandler.cancel_dump_traceback_later()
        signal.signal(signal.SIGALRM, previous)
        cleanup_servers()
    return result


unittest.TestCase.run = _guarded_run
unittest.TestCase._callTearDown = _isolated_tear_down
_runner_run = unittest.TextTestRunner.run


def _guarded_suite(self, test):
    # Add the final guard to the suite, so failures affect the exit code and report.
    class FinalGuard(unittest.TestCase):
        def runTest(self):
            after = snapshot()
            changed = [Path(k).relative_to(ORIGINAL_HOME) if Path(k).is_relative_to(ORIGINAL_HOME)
                       else Path(k).name for k in after.keys() | BEFORE.keys() if after.get(k) != BEFORE.get(k)]
            self.assertFalse(changed, "original runtime/socket changes: " + ", ".join(map(str, changed[:15])))
    return _runner_run(self, unittest.TestSuite([test, FinalGuard()]))


unittest.TextTestRunner.run = _guarded_suite
atexit.register(cleanup_servers)
