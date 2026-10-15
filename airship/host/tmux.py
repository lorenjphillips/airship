"""Explicit tmux sockets, read-only watched servers, and pane-scoped adoption handles."""

from __future__ import annotations

import os
import re
import shlex
import signal
import stat
import uuid
from pathlib import Path
from typing import Callable

from .. import config, errors, util
from ..model import PaneRow, UNIT_NAME_RE
from . import platform

MIN_VERSION = (3, 2)
TAG_PREFIX = "@airship_"
WRITE_VERBS = ("send-keys", "set-option", "kill-server", "kill-session", "kill-pane",
               "kill-window", "respawn-pane", "respawn-window", "new-session", "new-window",
               "rename-session", "rename-window", "resize-pane", "resize-window", "load-buffer",
               "paste-buffer", "split-window", "set-environment")
READ_VERBS = ("list-panes", "list-sessions", "capture-pane", "display-message", "show-options",
              "show-environment", "has-session")
ARGV_HOOK: Callable[[list[str], list[str]], None] | None = None

_TAGS = ("unit", "role", "runtime", "sid", "started", "dir", "origin", "host", "parent",
         "perm", "model", "effort", "weight", "framework", "move", "move_failed", "moved_from")
PANE_FIELDS = ("session_name", "window_index", "window_name", "pane_id", "pane_pid", "pane_dead",
               "pane_dead_status", "pane_dead_signal", "pane_current_command", "pane_start_command", "pane_current_path",
               "pane_title", "pane_active", "pane_width", "pane_height", "window_activity") + tuple(TAG_PREFIX + t for t in _TAGS)


def _settings(cfg=None) -> dict:
    return config.resolved(cfg if cfg is not None else config.load()).get("tmux", {})


def _invoke(sock: list[str], argv: list[str], *, input: str | None = None) -> util.Proc:
    if ARGV_HOOK is not None:
        ARGV_HOOK(list(sock), list(argv))
    # -N prevents even read-only commands from ever starting a missing server.
    return util.run(["tmux", *sock, "-N", *argv], input=input, timeout=10)


def _checked(sock: list[str], argv: list[str], *, input: str | None = None) -> util.Proc:
    p = _invoke(sock, argv, input=input)
    if not p.ok:
        message = util.one_line(p.err or p.out)
        if "duplicate session" in message:
            raise errors.refused(message, "already_exists")
        if "can't find pane" in message or "no such pane" in message:
            raise errors.not_found(message, "pane_not_found")
        raise errors.internal(f"tmux {argv[0]} failed: {message}", details={"exit": p.rc})
    return p


def _int(text: str) -> int | None:
    try:
        return int(text)
    except ValueError:
        return None


def _unquote(text: str) -> str:
    if len(text) >= 2 and text[0] == text[-1] == '"':
        return re.sub(r"\\(.)", r"\1", text[1:-1])
    return text


def _shell_inner(start: str) -> str:
    try:
        argv = shlex.split(start)
    except ValueError:
        return start
    shells = {s.lstrip("-") for s in platform.SHELLS} | {Path(platform.login_shell()).name}
    if argv and Path(argv[0]).name.lstrip("-") in shells:
        for i, arg in enumerate(argv[1:-1], 1):
            if arg == "--command" or (arg.startswith("-") and not arg.startswith("--") and "c" in arg):
                return argv[i + 1]
    return start


def _running(sock: list[str]) -> bool:
    p = _invoke(sock, ["list-sessions"])
    return p.ok or (p.rc == 1 and p.err.strip() == "no sessions")


def _panes(sock: list[str], name: str, path: str, *, reap: bool = False) -> list[PaneRow]:
    # PTY EOF (pane_dead) can precede SIGCHLD (pane_dead_status), notably on 3.4.
    # Re-read the entire snapshot: merging by pane id could retain a previous
    # process's status across a concurrent respawn. One budget covers all panes.
    # Signal deaths legitimately have no exit status; pane_dead_signal is absent
    # on 3.2, so bound the wait even when that distinction is unavailable.
    rows, pending = _pane_snapshot(sock, name, path)
    if pending and reap:
        # tmux -D with libutempter can lose SIGCHLD during PTY cleanup.
        # Retrying alone leaves the child a zombie indefinitely.
        # Mirror upstream's fix: ask the owned server to reap again. Resolve its
        # PID through this exact socket; never signal a foreign server or pane.
        p = _invoke(sock, ["display-message", "-p", "#{pid}"])
        pid = _int(p.out.strip()) if p.ok else None
        if pid is not None and pid > 1:
            try:
                os.kill(pid, signal.SIGCHLD)
            except OSError:
                pass  # The server may have exited between the two observations.
    for _ in range(10):
        if not pending:
            break
        util.sleep(0.03)
        rows, pending = _pane_snapshot(sock, name, path)
    return rows


def _pane_snapshot(sock, name, path):
    # q escapes delimiters/newlines in names, paths and titles. Unescape each field separately.
    fmt = "\t".join("#{q:" + f + "}" for f in PANE_FIELDS)
    p = _invoke(sock, ["list-panes", "-a", "-F", fmt])
    rows = []
    pending = False
    if not p.ok:
        return rows, pending
    for line in p.out.splitlines():
        parts = line.split("\t")
        if len(parts) != len(PANE_FIELDS):
            continue
        # tmux q uses shell quoting (including backslash escapes), rather than JSON quoting.
        def decode(value):
            try:
                return shlex.split(value)[0] if value else ""
            except (ValueError, IndexError):
                return value
        f = dict(zip(PANE_FIELDS, map(decode, parts)))
        if f["pane_dead"] == "1" and not f["pane_dead_status"] and not f["pane_dead_signal"]:
            pending = True
        tags = {t: f[TAG_PREFIX + t] for t in _TAGS if f[TAG_PREFIX + t]}
        if f["window_activity"]:
            tags["window_activity"] = f["window_activity"]
        rows.append(PaneRow(server=name, socket=path, session=f["session_name"],
                            window=_int(f["window_index"]) or 0, window_name=f["window_name"],
                            pane_id=f["pane_id"], pane_pid=_int(f["pane_pid"]),
                            pane_dead=f["pane_dead"] == "1", dead_status=_int(f["pane_dead_status"]),
                            command=f["pane_current_command"], start_command=_unquote(f["pane_start_command"]),
                            cwd=f["pane_current_path"], title=f["pane_title"], active=f["pane_active"] == "1",
                            width=_int(f["pane_width"]), height=_int(f["pane_height"]), tags=tags))
    return rows, pending


def _capture(sock, pane_id, lines, escapes, join):
    argv = ["capture-pane", "-p", "-t", pane_id]
    if lines is not None:
        if lines <= 0:
            return ""
        argv += ["-S", str(-lines)]
    if escapes:
        argv.append("-e")
    if join:
        argv.append("-J")
    out = _checked(sock, argv).out
    # -S is relative to the top of the visible pane, so trim the combined history + screen. A short
    # screen ends in blank rows; drop them so the last N lines are the ones with content.
    if lines is None:
        return out.rstrip("\n")
    rows = out.splitlines()
    while rows and not rows[-1].strip():
        rows.pop()
    return "\n".join(rows[-lines:])


def _display(sock, target, fmt):
    return _checked(sock, ["display-message", "-p", "-t", target, fmt]).out.rstrip("\n")


def _set_tags(sock, pane_id, tags):
    for k in tags:
        if not re.fullmatch(r"[A-Za-z0-9_]+", k):
            raise errors.usage(f"invalid tmux tag: {k!r}", "invalid_value")
    for k, v in tags.items():
        argv = ["set-option", "-p", "-t", pane_id]
        argv += ["-u", TAG_PREFIX + k] if v is None else [TAG_PREFIX + k, str(v)]
        _checked(sock, argv)


def _send_text(sock, pane_id, text, paste, enter):
    if paste:
        buf = "airship-" + uuid.uuid4().hex
        _checked(sock, ["load-buffer", "-b", buf, "-"], input=text)
        try:
            _checked(sock, ["paste-buffer", "-p", "-r", "-t", pane_id, "-b", buf])
        finally:
            _invoke(sock, ["delete-buffer", "-b", buf])
    elif text:
        _checked(sock, ["send-keys", "-l", "-t", pane_id, "--", text])
    if enter:
        _checked(sock, ["send-keys", "-t", pane_id, "Enter"])


def _attach(sock, path, target, nest):
    current = os.environ.get("TMUX", "").split(",")[0]
    if current and os.path.realpath(current) == path:
        return ["tmux", *sock, "switch-client", "-t", target]
    if current and not nest:
        raise errors.refused("attaching from another tmux server requires --nest", "nested_attach")
    return ["tmux", *sock, "attach-session", "-t", target]


def _command(argv, env):
    # Multiple tmux arguments bypass its default shell (and the user's shell startup files).
    if not argv or any("\0" in a for a in argv):
        raise errors.usage("a non-empty command without NUL bytes is required")
    if env:
        if any(not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", k) or not isinstance(v, str) or "\0" in v for k, v in env.items()):
            raise errors.usage("invalid environment variable")
        argv = ["env", "--", *(f"{k}={v}" for k, v in env.items()), *argv]
    return ["/bin/sh", "-c", "exec " + shlex.join(argv)]


class Server:
    """The airship-managed tmux server on this host."""

    def __init__(self, socket: str | None = None, *, path: str | None = None) -> None:
        self._name = socket or (Path(path).name if path else _settings().get("socket", "airship"))
        self._path = resolve_socket(path or self._name)
        self._sock = ["-S", self._path] if path or "/" in self._name else ["-L", self._name]

    @property
    def name(self) -> str:
        return self._name

    @property
    def socket_path(self) -> str:
        return self._path

    def running(self) -> bool:
        return _running(self._sock)

    def ensure(self) -> dict:
        from . import server
        return server._ensure(self)

    def panes(self) -> list[PaneRow]:
        return _panes(self._sock, "airship", self.socket_path, reap=True)

    def pane(self, pane_id: str) -> PaneRow | None:
        return next((p for p in self.panes() if p.pane_id == pane_id), None)

    def has_session(self, name: str) -> bool:
        return _invoke(self._sock, ["has-session", "-t", "=" + name]).ok

    def new_session(self, name: str, argv: list[str], *, cwd: str, env: dict[str, str] | None = None,
                    window_name: str | None = None, tags: dict[str, str] | None = None) -> PaneRow:
        if not UNIT_NAME_RE.fullmatch(name):
            raise errors.usage(f"invalid session name: {name!r}", "invalid_name")
        command = _command(argv, env)
        self.ensure()
        if self.has_session(name):
            raise errors.refused(f"session {name} already exists", "already_exists")
        # Start a held pane so remain-on-exit and tags are installed even for instant commands.
        args = ["new-session", "-d", "-P", "-F", "#{pane_id}", "-s", name, "-c", cwd]
        if window_name:
            args += ["-n", window_name]
        pane_id = _checked(self._sock, [*args, "/bin/sleep", "2147483647"]).out.strip()
        self.set_window_opts(pane_id, {"remain-on-exit": "on", "automatic-rename": "off"})
        if tags:
            self.set_tags(pane_id, tags)
        _checked(self._sock, ["respawn-pane", "-k", "-t", pane_id, "-c", cwd, *command])
        row = self.pane(pane_id)
        if row is None:
            raise errors.not_found(f"new pane {pane_id} disappeared", "pane_not_found")
        return row

    def respawn(self, target: str, argv: list[str], *, cwd: str | None = None,
                env: dict[str, str] | None = None) -> None:
        args = ["respawn-pane", "-k", "-t", target]
        if cwd is not None:
            args += ["-c", cwd]
        _checked(self._sock, [*args, *_command(argv, env)])

    def kill_session(self, name: str) -> None:
        if self.has_session(name):
            _checked(self._sock, ["kill-session", "-t", "=" + name])

    def kill_pane(self, pane_id: str) -> None:
        if self.pane(pane_id) is not None:
            _checked(self._sock, ["kill-pane", "-t", pane_id])

    def rename_session(self, old: str, new: str) -> None:
        if not UNIT_NAME_RE.fullmatch(new):
            raise errors.usage(f"invalid session name: {new!r}", "invalid_name")
        _checked(self._sock, ["rename-session", "-t", "=" + old, new])

    def set_tags(self, pane_id: str, tags: dict[str, str | None]) -> None:
        _set_tags(self._sock, pane_id, tags)

    def set_window_opts(self, target: str, opts: dict[str, str]) -> None:
        for k, v in opts.items():
            _checked(self._sock, ["set-option", "-w", "-t", target, k, v])

    def capture(self, pane_id: str, *, lines: int | None = None, escapes: bool = False,
                join: bool = False) -> str:
        return _capture(self._sock, pane_id, lines, escapes, join)

    def send_text(self, pane_id: str, text: str, *, paste: bool = True, enter: bool = True) -> None:
        _send_text(self._sock, pane_id, text, paste, enter)

    def send_key(self, pane_id: str, *keys: str) -> None:
        if keys:
            _checked(self._sock, ["send-keys", "-t", pane_id, "--", *keys])

    def display(self, target: str, fmt: str) -> str:
        return _display(self._sock, target, fmt)

    def start_command(self, pane_id: str) -> str:
        return _unquote(self.display(pane_id, "#{pane_start_command}"))

    def environment(self, name: str | None = None) -> dict[str, str]:
        args = ["show-environment", "-g"] + ([name] if name is not None else [])
        p = _invoke(self._sock, args)
        return dict(line.split("=", 1) for line in p.out.splitlines()
                    if "=" in line and not line.startswith("-")) if p.ok else {}

    def attach_argv(self, target: str, *, nest: bool = False) -> list[str]:
        return _attach(self._sock, self.socket_path, target, nest)


class ForeignServer:
    """A watched tmux server airship does not own. Read-only."""

    def __init__(self, name: str, path: str) -> None:
        self.name = name
        self._path = resolve_socket(path)
        self._sock = ["-S", self._path]

    @property
    def socket_path(self) -> str:
        return self._path

    def running(self) -> bool:
        p = _invoke(self._sock, ["list-panes", "-a", "-F", "#{pane_id}"])
        return p.ok or (p.rc == 1 and p.err.strip() == "no sessions")

    def panes(self) -> list[PaneRow]:
        return _panes(self._sock, self.name, self.socket_path)

    def pane(self, pane_id: str) -> PaneRow | None:
        return next((p for p in self.panes() if p.pane_id == pane_id), None)

    def capture(self, pane_id: str, *, lines: int | None = None, escapes: bool = False,
                join: bool = False) -> str:
        return _capture(self._sock, pane_id, lines, escapes, join)

    def display(self, target: str, fmt: str) -> str:
        return _display(self._sock, target, fmt)

    def show_option(self, pane_id: str, option: str) -> str:
        if not option.startswith("@"):
            raise errors.usage("expected a tmux user option")
        return _invoke(self._sock, ["show-options", "-pqv", "-t", pane_id, option]).out.rstrip("\n")

    def attach_argv(self, target: str, *, nest: bool = False) -> list[str]:
        return _attach(self._sock, self.socket_path, target, nest)


class AdoptedPane:
    """Write handle for exactly one adopted pane on a foreign server."""

    def __init__(self, server: ForeignServer, pane_id: str) -> None:
        if not re.fullmatch(r"%[0-9]+", pane_id):
            raise errors.usage("an adopted handle requires an exact pane id")
        self._server, self._pane_id = server, pane_id

    def send_text(self, text: str, *, paste: bool = True, enter: bool = True) -> None:
        _send_text(self._server._sock, self._pane_id, text, paste, enter)

    def send_key(self, *keys: str) -> None:
        if keys:
            _checked(self._server._sock, ["send-keys", "-t", self._pane_id, "--", *keys])

    def capture(self, *, lines: int | None = None, escapes: bool = False) -> str:
        return self._server.capture(self._pane_id, lines=lines, escapes=escapes)

    def set_tags(self, tags: dict[str, str | None]) -> None:
        if set(tags) - {"unit", "origin", "host"}:
            raise errors.refused("only unit, origin and host tags may be set on adopted panes", "not_managed")
        _set_tags(self._server._sock, self._pane_id, tags)


def managed(cfg=None) -> Server:
    return Server(socket=_settings(cfg).get("socket", "airship"))


def watched(cfg=None) -> list[ForeignServer]:
    settings = _settings(cfg)
    own = resolve_socket(settings.get("socket", "airship"))
    found: dict[str, ForeignServer] = {}
    for entry in settings.get("watch", ["default"]):
        if entry == "*":
            directory = Path(resolve_socket("default")).parent
            try:
                entries = [str(p) for p in sorted(directory.iterdir()) if stat.S_ISSOCK(p.stat().st_mode)]
            except OSError:
                entries = []
        else:
            entries = [entry]
        for item in entries:
            path = resolve_socket(item)
            if path != own and path not in found:
                found[path] = ForeignServer(Path(item).name, path)
    return list(found.values())


def resolve_socket(name_or_path: str) -> str:
    if not name_or_path or "\0" in name_or_path:
        raise errors.usage("invalid tmux socket", "invalid_value")
    path = Path(name_or_path).expanduser()
    if "/" not in name_or_path:
        path = Path(os.environ.get("TMUX_TMPDIR") or "/tmp") / f"tmux-{os.getuid()}" / path
    return os.path.realpath(path)


def version() -> tuple[int, ...] | None:
    p = _invoke(["-L", "airship"], ["-V"])
    return (util.version_tuple(p.out) or None) if p.ok else None
