"""Process table, trees, cwds, open files, ports and kills (macOS lsof/ps, Linux /proc).

Rows are dicts: {pid, ppid, pgid, uid, args, argv, comm, start}. `argv` is exact on Linux
(`/proc/<pid>/cmdline`) and whitespace-split on macOS; `start` is epoch seconds.
"""

from __future__ import annotations

import os
import shlex
import signal
import sys
import time

from .. import util


PROC = "/proc"   # Linux procfs root (a test seam)


def _linux() -> bool:
    return sys.platform.startswith("linux")


def _c_env() -> dict[str, str]:
    return {**os.environ, "LC_ALL": "C"}


# ---------------------------------------------------------------------------------------------
# Table


def _ps_table() -> list[dict]:
    p = util.run(["ps", "-A", "-o", "pid=,ppid=,pgid=,uid=,lstart=,args="], timeout=15, env=_c_env())
    rows = []
    for line in p.out.splitlines():
        f = line.split(None, 9)
        if len(f) < 9 or not all(x.lstrip("-").isdigit() for x in f[:4]):
            continue
        try:
            start = int(time.mktime(time.strptime(" ".join(f[4:9]), "%a %b %d %H:%M:%S %Y")))
        except ValueError:
            start = 0
        args = f[9] if len(f) > 9 else ""
        argv = args.split()
        rows.append({"pid": int(f[0]), "ppid": int(f[1]), "pgid": int(f[2]), "uid": int(f[3]),
                     "args": args, "argv": argv, "comm": _comm(argv), "start": start})
    return rows


def _comm(argv: list[str]) -> str:
    return os.path.basename(argv[0]) if argv else ""


def _boot_time() -> float:
    try:
        with open(os.path.join(PROC, "stat")) as fh:
            for line in fh:
                if line.startswith("btime "):
                    return float(line.split()[1])
    except OSError:
        pass
    return 0.0


def _proc_stat(pid: int) -> list[str] | None:
    """Fields of /proc/<pid>/stat after the `(comm)` field (index 0 = state)."""
    try:
        with open(os.path.join(PROC, str(pid), "stat")) as fh:
            raw = fh.read()
    except OSError:
        return None
    end = raw.rfind(")")
    return raw[end + 2:].split() if end > 0 else None


def _proc_table() -> list[dict]:
    boot, hz = _boot_time(), os.sysconf("SC_CLK_TCK") if hasattr(os, "sysconf") else 100
    rows = []
    try:
        entries = os.listdir(PROC)
    except OSError:
        return rows
    for name in entries:
        if not name.isdigit():
            continue
        pid = int(name)
        st = _proc_stat(pid)
        if st is None or len(st) < 20:
            continue
        try:
            with open(os.path.join(PROC, name, "cmdline"), "rb") as fh:
                argv = [a.decode(errors="replace") for a in fh.read().split(b"\0") if a]
            uid = os.stat(os.path.join(PROC, name)).st_uid
        except OSError:
            continue
        if not argv:   # kernel threads: show the comm like ps does
            try:
                with open(os.path.join(PROC, name, "comm")) as fh:
                    argv = [f"[{fh.read().strip()}]"]
            except OSError:
                argv = []
        try:
            rows.append({"pid": pid, "ppid": int(st[1]), "pgid": int(st[2]), "uid": uid,
                         "args": " ".join(argv), "argv": argv, "comm": _comm(argv),
                         "start": int(boot + int(st[19]) / hz)})
        except ValueError:
            continue
    rows.sort(key=lambda r: r["pid"])
    return rows


def proc_table() -> list[dict]:
    """Every process: {pid, ppid, pgid, uid, args, comm, start}."""
    return _proc_table() if _linux() else _ps_table()


def proc_tree(root: int, procs: list[dict]) -> list[dict]:
    """`root` and all its descendants, leaves last."""
    by_pid = {p["pid"]: p for p in procs}
    if root not in by_pid:
        return []
    kids: dict[int, list[dict]] = {}
    for p in procs:
        kids.setdefault(p["ppid"], []).append(p)
    out, seen, queue = [], {root}, [by_pid[root]]
    while queue:
        cur = queue.pop(0)
        out.append(cur)
        for child in sorted(kids.get(cur["pid"], []), key=lambda r: r["pid"]):
            if child["pid"] not in seen:
                seen.add(child["pid"])
                queue.append(child)
    return out


def ancestors(pid: int, procs: list[dict]) -> list[int]:
    """ppid chain from `pid` (exclusive) up to 1."""
    by_pid = {p["pid"]: p for p in procs}
    out: list[int] = []
    cur, seen = by_pid.get(pid), {pid}
    while cur is not None and cur["ppid"] > 0 and cur["ppid"] not in seen:
        seen.add(cur["ppid"])
        out.append(cur["ppid"])
        cur = by_pid.get(cur["ppid"])
    return out


# ---------------------------------------------------------------------------------------------
# Per-pid facts


def _pid_list(pids: list[int]) -> list[int]:
    return sorted({int(p) for p in pids if int(p) > 0})


def _lsof(args: list[str], pids: list[int], writable: bool = False) -> dict[int, list[str]]:
    """`lsof -F pn` output grouped by pid (n lines only); `writable` keeps files open for writing."""
    p = util.run(["lsof", "-w", "-nP", *args, "-a", "-p", ",".join(map(str, pids)), "-Fpan" if writable else "-Fpn"], timeout=30)
    res: dict[int, list[str]] = {}
    pid, mode = None, ""
    for line in p.out.splitlines():
        if line.startswith("p") and line[1:].isdigit():
            pid, mode = int(line[1:]), ""
        elif line.startswith("a"):
            mode = line[1:].strip()
        elif line.startswith("n") and pid is not None:
            if not writable or mode in ("w", "u"):
                res.setdefault(pid, []).append(line[1:])
            mode = ""
    return res


def proc_cwds(pids: list[int]) -> dict[int, str]:
    """Working directory per pid (missing pids omitted)."""
    pids = _pid_list(pids)
    if not pids:
        return {}
    if _linux():
        out = {}
        for pid in pids:
            try:
                out[pid] = os.readlink(os.path.join(PROC, str(pid), "cwd"))
            except OSError:
                pass
        return out
    return {pid: names[0] for pid, names in _lsof(["-d", "cwd"], pids).items() if names}


def _fd_links(pid: int, writable: bool = False) -> list[str]:
    d = os.path.join(PROC, str(pid), "fd")
    try:
        fds = os.listdir(d)
    except OSError:
        return []
    out = []
    for fd in fds:
        try:
            if writable and not _fd_writable(pid, fd):
                continue
            out.append(os.readlink(os.path.join(d, fd)))
        except OSError:
            pass
    return out


def _fd_writable(pid: int, fd: str) -> bool:
    with open(os.path.join(PROC, str(pid), "fdinfo", fd)) as fh:
        flags = next((line.split()[1] for line in fh if line.startswith("flags:")), "0")
    return bool(int(flags, 8) & os.O_ACCMODE)


def open_files(pids: list[int], match: str | None = None, writable: bool = False) -> dict[int, list[str]]:
    """Open file paths per pid, optionally filtered by substring or to files open for writing."""
    pids = _pid_list(pids)
    if not pids:
        return {}
    if _linux():
        raw = {pid: _fd_links(pid, writable) for pid in pids}
    else:
        raw = _lsof(["-d", "^cwd,^txt,^rtd"], pids, writable)
    out = {}
    for pid, names in raw.items():
        files = sorted({n.removesuffix(" (deleted)") for n in names if n.startswith("/")
                        and (match is None or match in n)})
        if files:
            out[pid] = files
    return out


def _linux_listen_inodes() -> dict[str, int]:
    """socket inode → port for listening TCP sockets (state 0A)."""
    res: dict[str, int] = {}
    for name in ("tcp", "tcp6"):
        try:
            with open(os.path.join(PROC, "net", name)) as fh:
                next(fh, None)
                for line in fh:
                    f = line.split()
                    if len(f) > 9 and f[3] == "0A":
                        res[f[9]] = int(f[1].rsplit(":", 1)[1], 16)
        except (OSError, ValueError):
            continue
    return res


def listening_ports(pids: list[int]) -> dict[int, list[int]]:
    """TCP ports each pid listens on."""
    pids = _pid_list(pids)
    if not pids:
        return {}
    out: dict[int, set[int]] = {}
    if _linux():
        inodes = _linux_listen_inodes()
        for pid in pids:
            for link in _fd_links(pid):
                if link.startswith("socket:[") and link[8:-1] in inodes:
                    out.setdefault(pid, set()).add(inodes[link[8:-1]])
    else:
        for pid, names in _lsof(["-nP", "-iTCP", "-sTCP:LISTEN"], pids).items():
            for n in names:
                port = n.rsplit(":", 1)[-1]
                if port.isdigit():
                    out.setdefault(pid, set()).add(int(port))
    return {pid: sorted(ports) for pid, ports in out.items()}


# ---------------------------------------------------------------------------------------------
# Liveness and kills


def _zombie(pid: int) -> bool:
    if _linux():
        st = _proc_stat(pid)
        return not st or st[0] in ("Z", "X")
    p = util.run(["ps", "-o", "stat=", "-p", str(pid)], timeout=5)
    stat = p.out.strip()
    return not p.ok or not stat or stat.startswith("Z")


def pid_alive(pid: int) -> bool:
    """True when the pid exists (and is not a zombie)."""
    if pid <= 0:
        return False
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        pass
    except OSError:
        return False
    return not _zombie(pid)


def _signal(pids: list[int], sig: int) -> None:
    for pid in pids:
        try:
            os.kill(pid, sig)
        except OSError:
            pass


def _wait_gone(pids: list[int], timeout: float) -> list[int]:
    end = util.monotonic() + timeout
    alive = [p for p in pids if pid_alive(p)]
    while alive and util.monotonic() < end:
        util.sleep(0.1)
        alive = [p for p in alive if pid_alive(p)]
    return alive


def kill_pids(pids: list[int], grace: float = 5.0) -> list[int]:
    """TERM, wait `grace`, then KILL; leaves first. Returns pids still alive.

    `pids` is ordered root first (as `proc_tree` returns them); signals go in reverse."""
    me = os.getpid()
    order = [p for p in reversed(list(dict.fromkeys(int(p) for p in pids))) if p > 0 and p != me]
    _signal(order, signal.SIGTERM)
    alive = _wait_gone(order, grace)
    if not alive:
        return []
    _signal(alive, signal.SIGKILL)
    remaining = set(_wait_gone(alive, 2.0))
    return [p for p in order if p in remaining]


# ---------------------------------------------------------------------------------------------
# argv


def arg_value(args: list[str] | str, *flags: str) -> str | None:
    """The value after the first of `flags` in an argv (`--flag v` or `--flag=v`)."""
    if isinstance(args, str):
        try:
            toks = shlex.split(args)
        except ValueError:
            toks = [t.strip("'\"") for t in args.split()]
    else:
        toks = list(args)
    for i, tok in enumerate(toks):
        for f in flags:
            if tok == f and i + 1 < len(toks):
                return toks[i + 1]
            if tok.startswith(f + "="):
                return tok.split("=", 1)[1]
    return None
