"""FakeProcs: a scripted process table with the `airship.host.procs` API."""

from __future__ import annotations

import contextlib
from typing import Iterator
from unittest import mock


class FakeProcs:
    def __init__(self) -> None:
        self.procs: dict[int, dict] = {}
        self.cwds: dict[int, str] = {}
        self.files: dict[int, list[str]] = {}
        self.ports: dict[int, list[int]] = {}
        self.reads: dict[int, list[str]] = {}
        self.killed: list[int] = []
        self.unkillable: set[int] = set()

    def add(self, pid: int, ppid: int, args: list[str] | str, *, cwd: str | None = None,
            files: list[str] = (), reads: list[str] = (), ports: list[int] = (), uid: int = 501) -> dict:
        argv = args.split() if isinstance(args, str) else list(args)
        row = {"pid": pid, "ppid": ppid, "pgid": pid, "uid": uid, "args": " ".join(argv),
               "argv": argv, "comm": argv[0].rsplit("/", 1)[-1] if argv else "", "start": 0}
        self.procs[pid] = row
        if cwd:
            self.cwds[pid] = cwd
        if files:
            self.files[pid] = list(files)
        if reads:
            self.reads[pid] = list(reads)
        if ports:
            self.ports[pid] = list(ports)
        return row

    # --- the airship.host.procs API ---------------------------------------------------------

    def proc_table(self) -> list[dict]:
        return [dict(p) for p in self.procs.values()]

    def proc_tree(self, root: int, procs: list[dict]) -> list[dict]:
        by_parent: dict[int, list[dict]] = {}
        for p in procs:
            by_parent.setdefault(p["ppid"], []).append(p)
        start = next((p for p in procs if p["pid"] == root), None)
        if start is None:
            return []
        out, todo = [start], [root]
        while todo:
            pid = todo.pop(0)
            for child in by_parent.get(pid, []):
                out.append(child)
                todo.append(child["pid"])
        return out

    def ancestors(self, pid: int, procs: list[dict]) -> list[int]:
        by_pid = {p["pid"]: p for p in procs}
        out, cur, seen = [], by_pid.get(pid), set()
        while cur is not None and cur["ppid"] not in seen and cur["ppid"] > 0:
            seen.add(cur["ppid"])
            out.append(cur["ppid"])
            cur = by_pid.get(cur["ppid"])
        return out

    def proc_cwds(self, pids: list[int]) -> dict[int, str]:
        return {p: self.cwds[p] for p in pids if p in self.cwds}

    def open_files(self, pids: list[int], match: str | None = None, writable: bool = False) -> dict[int, list[str]]:
        out = {}
        for p in pids:
            fs = [f for f in self.files.get(p, []) + ([] if writable else self.reads.get(p, [])) if match is None or match in f]
            if fs:
                out[p] = fs
        return out

    def listening_ports(self, pids: list[int]) -> dict[int, list[int]]:
        return {p: list(self.ports[p]) for p in pids if p in self.ports}

    def kill_pids(self, pids: list[int], grace: float = 5.0) -> list[int]:
        alive = []
        for p in pids:
            if p in self.unkillable:
                alive.append(p)
                continue
            self.killed.append(p)
            self.procs.pop(p, None)
        return alive

    def pid_alive(self, pid: int) -> bool:
        return pid in self.procs

    def arg_value(self, args: list[str] | str, *flags: str) -> str | None:
        argv = args.split() if isinstance(args, str) else list(args)
        for i, tok in enumerate(argv):
            for f in flags:
                if tok == f and i + 1 < len(argv):
                    return argv[i + 1]
                if tok.startswith(f + "="):
                    return tok.split("=", 1)[1]
        return None

    @contextlib.contextmanager
    def installed(self) -> Iterator["FakeProcs"]:
        """Patch `airship.host.procs` to this table for the duration."""
        from airship.host import procs as real
        names = ("proc_table", "proc_tree", "ancestors", "proc_cwds", "open_files",
                 "listening_ports", "kill_pids", "pid_alive", "arg_value")
        with contextlib.ExitStack() as st:
            for n in names:
                st.enter_context(mock.patch.object(real, n, getattr(self, n)))
            yield self
