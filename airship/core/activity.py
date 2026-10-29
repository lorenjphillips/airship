"""One process/pane snapshot and memoized observations per invocation."""

from __future__ import annotations


import re
import shlex

from .. import config, store, paths, util, runtimes
from ..host import procs, tmux
from . import state
from ..model import Activity, Observation, PaneRow, PaneView, Unit

_EXIT = re.compile(r"\[airship: [A-Za-z0-9_-]+ exited \((-?\d+)\)")
_ANSI = re.compile(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07]*(?:\x07|\x1b\\)")
_SHELLS = frozenset({"sh", "bash", "zsh", "fish", "dash", "ksh", "nu"})


class Poll:
    """Read each server and process table once; share captures across all consumers."""

    def __init__(self, procs: list[dict] | None = None, rows: list[PaneRow] | None = None) -> None:
        self.procs = procs if procs is not None else []
        self._rows = list(rows or [])
        self.servers = {}
        self._views = {}
        self.cache = store.read_json(paths.state_dir() / "activity.json", {}) or {}
        self.budget = 40
        self.captured = 0
        self.truncated = False

    @classmethod
    def take(cls) -> "Poll":
        cfg = config.load()
        servers = [tmux.managed(cfg), *tmux.watched(cfg)]
        poll = cls(procs=procs.proc_table())
        poll.budget = cfg.raw.get("tmux", {}).get("capture_budget", 40)
        for srv in servers:
            poll.servers[srv.socket_path] = srv
            poll._rows.extend(srv.panes())
        return poll

    def view(self, row: PaneRow) -> PaneView:
        key = (row.socket, row.pane_id)
        if key not in self._views:
            srv = self.servers.get(row.socket)
            if srv is None:
                srv = tmux.Server(path=row.socket) if row.server == "airship" else tmux.ForeignServer(row.server, row.socket)
            def capture(pane, *, escapes=False):
                if self.captured >= self.budget:
                    self.truncated = True
                    return ""
                self.captured += 1
                raw = srv.capture(pane, escapes=True)
                pv._screens[True] = raw
                pv._screens[False] = _ANSI.sub("", raw)
                return pv._screens[escapes]
            pv = PaneView(row, procs.proc_tree(row.pane_pid or 0, self.procs), capture)
            # Dead panes still retain their final screen under remain-on-exit.
            if row.pane_dead:
                pv._screens[False] = capture(row.pane_id)
            pv._screens["_cache"] = self.cache
            self._views[key] = pv
        return self._views[key]

    def rows(self) -> list[PaneRow]:
        return list(self._rows)

    def _save(self):
        store.update_json(paths.state_dir() / "activity.json", lambda current: {**(current or {}), **self.cache})


def _runtime(pv):
    for p in pv.procs:
        argv = p.get("argv") or p.get("args") or p.get("command") or ""
        args = shlex.join(argv) if isinstance(argv, list) else argv
        name = runtimes.detect(args)
        if name:
            return name, p
    return None, None


def _observe(adapter, pv, st):
    try:
        obs = adapter.observe(pv, st, pv._screens.get("_cache", {}))
        obs.blocked = adapter.blocked(pv, st) or obs.blocked
        if not obs.session_id:
            obs.session_id = adapter.session_id(pv, st)
        return obs
    except Exception:
        return Observation(reason="nothing readable")


def _record_session(u, st, obs):
    """Persist exact adapter evidence only for the launch that was observed."""
    if not obs.session_id or obs.session_id == st.get("session_id"):
        return
    with store.locked(store.lock_path(paths.unit_state(u.name))):
        current = state.get(u.name) or {}
        if current and all(current.get(k) == st.get(k) for k in ("launch_id", "session_id", "pane_pid")):
            state.update(u.name, session_id=obs.session_id)
            u.session_id = obs.session_id


def unit_activity(u: Unit, pv: PaneView | None, st: dict, asks: list) -> tuple[Activity, Observation]:
    gone = pv is None or pv.row.pane_dead or pv.row.pane_pid != u.pane_pid
    screen = pv.screen() if pv and not gone else ""
    exited = _EXIT.search(screen)
    obs = Observation(session_id=st.get("session_id") or u.session_id,
                      last_message=st.get("last_message") or st.get("last") or "",
                      ctx_tokens=st.get("ctx_tokens"))
    if gone or exited or st.get("state") == "stopped":
        code = int(exited.group(1)) if exited else (pv.row.dead_status if pv else st.get("exit"))
        a = "stopped" if st.get("state") == "stopped" or not u.caps.oneshot else ("failed" if code else "done")
        reason = "adopted pane is gone" if u.in_place and gone else ""
        return Activity(a, reason, st.get("exited_seen") or st.get("updated")), obs
    refresh = st.get("refresh")
    phase = st.get("phase") or (refresh.get("phase") if isinstance(refresh, dict) else None)
    if phase:
        return Activity("refreshing", phase, st.get("updated")), obs
    if st.get("move") or (pv and pv.row.tags.get("move")):
        return Activity("moving", "move in progress", (st.get("move") or {}).get("since")), obs
    if u.kind == "runner":
        result = store.read_json(paths.unit_dir(u.name) / "result.json", {}) or {}
        if result:
            outcome = "done" if result.get("status") == "done" else "failed"
            return Activity(outcome, result.get("summary", ""), st.get("updated")), obs
        steps = store.read_json(paths.unit_dir(u.name) / "exec.json", {}) or {}
        latest = max((step for step in steps.values() if isinstance(step, dict)), key=lambda s: s.get("started", 0), default={})
        running = latest and latest.get("finished") is None
        return Activity("working", "agent step" if running else "runner", latest.get("started") or u.started), Observation(
            activity="working", last_message=latest.get("last_message", ""), session_id=latest.get("session_id"))
    if u.kind == "command" or not u.runtime:
        act, obs = pane_activity(pv)
    else:
        obs = _observe(runtimes.get(u.runtime), pv, st)
        act = Activity(obs.activity, obs.reason, obs.since)
    if obs.blocked:
        act = Activity("needs_you", obs.blocked.text, obs.blocked.since or obs.since)
    elif asks:
        first = asks[0].to_json() if hasattr(asks[0], "to_json") else asks[0]
        act = Activity("asked", first.get("question", ""), first.get("created"))
    return act, obs


def pane_activity(pv: PaneView) -> tuple[Activity, Observation]:
    if pv.row.pane_dead:
        return Activity("stopped"), Observation(activity="stopped")
    name, _ = _runtime(pv)
    if name:
        obs = _observe(runtimes.get(name), pv, {})
        act = Activity("needs_you", obs.blocked.text, obs.blocked.since) if obs.blocked else Activity(obs.activity, obs.reason, obs.since)
        return act, obs
    cmd = pv.row.command.rsplit("/", 1)[-1]
    act = Activity("shell" if cmd in _SHELLS else "running", "" if cmd in _SHELLS else cmd)
    return act, Observation(activity=act.activity, reason=act.reason,
                            last_message=util.one_line(pv.screen().splitlines()[-1]) if pv.screen().strip() else "")
