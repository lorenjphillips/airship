"""Read-only discovery of unmanaged panes; writes require adoption."""

from __future__ import annotations


import shlex

from .. import runtimes
from .activity import pane_activity, _runtime
from . import state


def other_rows(poll) -> list[dict]:
    out = []
    for row in poll.rows():
        st = state.get(row.unit) if row.unit else None
        same = st and st.get("pane_pid") == row.pane_pid and st.get("socket") == row.socket
        managed = row.unit and (same or row.server == "airship" and not st)
        if managed or row.pane_dead:
            continue
        pv = poll.view(row)
        runtime, process = _runtime(pv)
        act, obs = pane_activity(pv)
        permission = None
        if runtime:
            argv = process.get("argv") or process.get("args") or []
            argv = shlex.split(argv) if isinstance(argv, str) else argv
            observed = runtimes.get(runtime).parse_observed(argv)
            mode = observed.get("permission")
            if mode:
                permission = {"mode": mode, "source": "observed"}
        adoptable = bool(runtime and obs.session_id)
        text = pv.screen()
        title = row.window_name or row.command
        if runtime and title == row.command.rsplit("/", 1)[-1]:
            title = runtime
        out.append({"id": f"{row.server}:{row.pane_id}", "server": row.server, "socket": row.socket,
                    "target": row.target, "session": row.session, "window": row.window,
                    "pane_id": row.pane_id, "pane_pid": row.pane_pid,
                    "name": title, "command": row.command, "cwd": row.cwd,
                    "runtime": runtime, "session_id": obs.session_id, "activity": act.activity,
                    "activity_reason": act.reason, "activity_since": act.since,
                    "last_line": text.rstrip().splitlines()[-1] if text.strip() else "",
                    "blocked": obs.blocked.to_json() if obs.blocked else None, "permissions": permission,
                    "adoptable": {"in_place": adoptable, "reparent": adoptable,
                                  "reason": "" if adoptable else ("no session id; send it a first prompt, then retry" if runtime else "no supported runtime process")}})
    return out
