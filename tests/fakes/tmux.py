"""FakeServer: an in-memory tmux server with the `airship.host.tmux.Server` API."""

from __future__ import annotations

import contextlib
import re
from typing import Iterator
from unittest import mock

from airship import errors
from airship.model import PaneRow


class FakeServer:
    """Sessions, panes, tags and screens in memory. Every call is appended to `calls` as
    (verb, args) so tests can assert what would have reached tmux."""

    def __init__(self, socket: str | None = None, *, path: str | None = None) -> None:
        self._name = socket or "airship-test"
        self._path = path or f"/tmp/fake-tmux/{self._name}"
        self._running = False
        self._next_pane = 0
        self.rows: dict[str, PaneRow] = {}
        self.screens: dict[str, str] = {}
        self.sent: list[tuple[str, str]] = []
        self.keys: list[tuple[str, tuple[str, ...]]] = []
        self.window_opts: dict[str, dict[str, str]] = {}
        self.env: dict[str, str] = {}
        self.calls: list[tuple[str, tuple]] = []
        self.argv: dict[str, list[str]] = {}

    def _log(self, verb: str, *args) -> None:
        self.calls.append((verb, args))

    def _row(self, pane_id: str) -> PaneRow:
        row = self.rows.get(pane_id)
        if row is None:
            raise errors.not_found(f"no pane {pane_id}", "pane_not_found")
        return row

    def _by_target(self, target: str) -> PaneRow:
        if target.startswith("%"):
            return self._row(target)
        session = target.split(":", 1)[0]
        for row in self.rows.values():
            if row.session == session:
                return row
        raise errors.not_found(f"no session {session}", "unit_not_found")

    # --- the Server API -----------------------------------------------------------------------

    @property
    def name(self) -> str:
        return self._name

    @property
    def socket_path(self) -> str:
        return self._path

    def running(self) -> bool:
        return self._running

    def ensure(self) -> dict:
        self._log("ensure")
        self._running = True
        return {"socket": self._path, "running": True, "pid": 1, "hosted_by": "cli",
                "service": None, "rehost_pending": False}

    def panes(self) -> list[PaneRow]:
        return list(self.rows.values()) if self._running else []

    def pane(self, pane_id: str) -> PaneRow | None:
        return self.rows.get(pane_id)

    def has_session(self, name: str) -> bool:
        return any(r.session == name for r in self.rows.values())

    def new_session(self, name: str, argv: list[str], *, cwd: str, env: dict[str, str] | None = None,
                    window_name: str | None = None, tags: dict[str, str] | None = None) -> PaneRow:
        self._log("new-session", name, tuple(argv))
        if not self._running:
            self.ensure()
        if self.has_session(name):
            raise errors.refused(f"session {name} already exists", "already_exists")
        pane_id = f"%{self._next_pane}"
        self._next_pane += 1
        row = PaneRow(server="airship", socket=self._path, session=name, window=0,
                      pane_id=pane_id, window_name=window_name or (argv[0] if argv else ""),
                      pane_pid=10_000 + self._next_pane, command=argv[0] if argv else "",
                      start_command=" ".join(argv), cwd=cwd, tags=dict(tags or {}))
        self.rows[pane_id] = row
        self.screens[pane_id] = ""
        self.argv[pane_id] = list(argv)
        return row

    def respawn(self, target: str, argv: list[str], *, cwd: str | None = None,
                env: dict[str, str] | None = None) -> None:
        self._log("respawn-pane", target, tuple(argv))
        row = self._by_target(target)
        row.pane_dead = False
        row.dead_status = None
        row.start_command = " ".join(argv)
        row.command = argv[0] if argv else ""
        if cwd:
            row.cwd = cwd
        self.argv[row.pane_id] = list(argv)

    def kill_session(self, name: str) -> None:
        self._log("kill-session", name)
        for pid in [p for p, r in self.rows.items() if r.session == name]:
            del self.rows[pid]
            self.screens.pop(pid, None)

    def kill_pane(self, pane_id: str) -> None:
        self._log("kill-pane", pane_id)
        self.rows.pop(pane_id, None)
        self.screens.pop(pane_id, None)

    def rename_session(self, old: str, new: str) -> None:
        self._log("rename-session", old, new)
        if self.has_session(new):
            raise errors.refused(f"session {new} already exists", "already_exists")
        for row in self.rows.values():
            if row.session == old:
                row.session = new

    def set_tags(self, pane_id: str, tags: dict[str, str | None]) -> None:
        self._log("set-option", pane_id, tuple(sorted(tags.items(), key=lambda kv: kv[0])))
        row = self._row(pane_id)
        for k, v in tags.items():
            if v is None:
                row.tags.pop(k, None)
            else:
                row.tags[k] = str(v)

    def set_window_opts(self, target: str, opts: dict[str, str]) -> None:
        self._log("set-window-option", target, tuple(opts.items()))
        self.window_opts.setdefault(target, {}).update(opts)

    def capture(self, pane_id: str, *, lines: int | None = None, escapes: bool = False,
                join: bool = False) -> str:
        self._log("capture-pane", pane_id)
        text = self.screens.get(pane_id, "")
        if not escapes:
            text = re.sub(r"\x1b\[[0-9;]*m", "", text)
        if lines:
            text = "\n".join(text.splitlines()[-lines:])
        return text

    def send_text(self, pane_id: str, text: str, *, paste: bool = True, enter: bool = True) -> None:
        self._log("paste-buffer" if paste else "send-keys", pane_id, text)
        self._row(pane_id)
        self.sent.append((pane_id, text))

    def send_key(self, pane_id: str, *keys: str) -> None:
        self._log("send-keys", pane_id, keys)
        self._row(pane_id)
        self.keys.append((pane_id, tuple(keys)))

    def display(self, target: str, fmt: str) -> str:
        row = self._by_target(target)
        values = {"pane_id": row.pane_id, "session_name": row.session,
                  "pane_pid": str(row.pane_pid or ""), "pane_current_path": row.cwd,
                  "pane_dead": "1" if row.pane_dead else "0",
                  "remain-on-exit": self.window_opts.get(row.target, {}).get("remain-on-exit", "off")}
        return re.sub(r"#\{([a-z_-]+)\}", lambda m: values.get(m.group(1), ""), fmt)

    def start_command(self, pane_id: str) -> str:
        return self._row(pane_id).start_command

    def environment(self, name: str | None = None) -> dict[str, str]:
        if name is None:
            return dict(self.env)
        return {name: self.env[name]} if name in self.env else {}

    def attach_argv(self, target: str, *, nest: bool = False) -> list[str]:
        return ["tmux", "-L", self._name, "attach-session", "-t", target]

    # --- test helpers ---------------------------------------------------------------------------

    def set_screen(self, pane_id: str, text: str) -> None:
        self.screens[pane_id] = text

    def exit_pane(self, pane_id: str, status: int = 0) -> None:
        row = self._row(pane_id)
        row.pane_dead = True
        row.dead_status = status

    @contextlib.contextmanager
    def installed(self) -> Iterator["FakeServer"]:
        """Make `airship.host.tmux.managed()` return this server."""
        from airship.host import tmux as real
        with mock.patch.object(real, "managed", lambda cfg=None: self):
            yield self
