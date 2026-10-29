"""Archive before removal so failures never lose a session's resume identity."""

from __future__ import annotations


import hashlib
import shutil
from typing import TYPE_CHECKING

from .. import errors, paths, store, util, runtimes
from ..model import HistoryRecord, Unit, UnitSpec
from . import state

if TYPE_CHECKING:
    import argparse
    from ..context import Ctx


def records(limit: int | None = None, name: str | None = None) -> list[HistoryRecord]:
    if limit is not None and limit < 0:
        raise errors.usage("history limit must be nonnegative", "invalid_value")
    out = []
    for file in paths.history_dir().glob("h-*.json"):
        raw = store.read_json(file, {})
        if isinstance(raw, dict) and raw.get("id") == file.stem and raw.get("host") and raw.get("name") and (name is None or raw["name"] == name):
            out.append(HistoryRecord.from_json(raw))
    out.sort(key=lambda r: (r.closed or 0, r.id), reverse=True)
    return out if limit is None else out[:limit]


def get(id: str) -> HistoryRecord:
    raw = store.read_json(paths.history_file(id), {})
    if not isinstance(raw, dict) or raw.get("id") != id:
        raise errors.not_found(f"no history record {id}", "history_not_found")
    return HistoryRecord.from_json(raw)


def archive(u: Unit, *, reason: str = "", exit: int | None = None, moved_to: str | None = None, move_id: str | None = None, adopted_as: str | None = None) -> HistoryRecord:
    return _archive(u, reason=reason, exit=exit, moved_to=moved_to, move_id=move_id, adopted_as=adopted_as)


def _archive(u, *, poll=None, reason="", exit=None, moved_to=None, move_id=None, adopted_as=None):
    from .activity import Poll
    st = state.get(u.name) or {}
    poll = poll or Poll.take()
    row = next((r for r in poll.rows() if r.socket == u.socket and r.pane_id == u.pane_id and r.pane_pid == u.pane_pid), None)
    pv = poll.view(row) if row else None
    sid = st.get("session_id") or u.session_id
    if not sid and u.runtime and pv:
        sid = runtimes.get(u.runtime).session_id(pv, st)
        if sid and state.get(u.name):
            state.update(u.name, session_id=sid)
    identity = repr((u.host, u.name, u.started, sid, u.pane_pid)).encode()
    id = "h-" + hashlib.sha256(identity).hexdigest()[:12]
    file = paths.history_file(id)
    with store.locked(store.lock_path(file)):
        if file.exists():
            return get(id)
        spec = store.read_json(paths.unit_dir(u.name) / "spec.json", None)
        if spec is None:
            spec = UnitSpec(name=u.name, role=u.role, kind=u.kind, runtime=u.runtime,
                            cwd=u.dir, caps=u.caps, model=u.model, provider=u.provider, effort=u.effort,
                            ctx_limit=u.ctx_limit, ctx_limit_source=st.get("ctx_limit_source"),
                            context_snapshot=st.get("context_snapshot"), tags=u.tags, weight=u.weight).to_json()
        for key in ("ctx_limit", "ctx_limit_source", "context_snapshot"):
            if key in st:
                spec[key] = st[key]
        text = pv.screen() if pv else st.get("last_message") or st.get("last") or ""
        rec = HistoryRecord(id=id, host=u.host, name=u.name, role=u.role, runtime=u.runtime,
                            cwd=u.dir, session_id=sid, started=u.started, closed=util.now(),
                            exit=exit if exit is not None else (row.dead_status if row else st.get("exit")),
                            last_line=text.rstrip().splitlines()[-1] if text.strip() else reason,
                            model=u.model, provider=u.provider, tags=dict(u.tags), origin=u.origin, moved_to=moved_to,
                            move_id=move_id, adopted_as=adopted_as, spec=spec,
                            resumable=bool(sid or spec.get("kind") in ("runner", "command")))
        store.write_json(file, rec.to_json())
        return rec


def close(u: Unit, *, reason: str = "closed") -> HistoryRecord:
    from . import units
    from .activity import Poll
    from ..host import procs, tmux
    with store.locked(store.lock_path(paths.unit_state(u.name))):
        current = state.get(u.name)
        if not current:
            raise errors.not_found(f"no unit {u.name}", "unit_not_found")
        if (current.get("started"), current.get("pane_pid")) != (u.started, u.pane_pid):
            raise errors.not_ready("unit changed before close", "busy")
        units.refuse_if_moving(u)
        rec = archive(u, reason=reason)
        poll = Poll.take()
        if not u.in_place:
            remaining = procs.kill_pids(list(reversed(units._agent_pids(u, poll))))
            if remaining:
                raise errors.not_ready("unit processes are still running", "busy")
        if u.in_place:
            remaining = procs.kill_pids(list(reversed(units._agent_pids(u, poll))))
            if remaining:
                raise errors.not_ready("adopted process is still running", "busy")
            srv = tmux.ForeignServer(u.server, u.socket) if u.server != "airship" else tmux.managed()
            row = srv.pane(u.pane_id)
            if row and row.pane_pid == u.pane_pid:
                tmux.AdoptedPane(srv, u.pane_id).set_tags({"unit": None, "origin": None, "host": None})
        else:
            srv = tmux.Server(path=u.socket)
            row = srv.pane(u.pane_id) if u.pane_id else None
            if row and row.pane_pid == u.pane_pid and srv.has_session(u.name):
                srv.kill_session(u.name)
        state.delete(u.name)
        shutil.rmtree(paths.unit_dir(u.name), ignore_errors=True)
        return rec


def _candidates(units, poll, grace):
    from .activity import unit_activity
    rows = {(r.socket, r.pane_id): r for r in poll.rows()}
    out, skipped = [], []
    for u in units:
        with store.locked(store.lock_path(paths.unit_state(u.name))):
            st = state.get(u.name) or {}
            if not st or (st.get("started"), st.get("pane_pid")) != (u.started, u.pane_pid):
                continue
            if state.leased(u.name):
                skipped.append({"unit": u.id, "reason": "moving"})
                continue
            row = rows.get((u.socket, u.pane_id))
            act, _ = unit_activity(u, poll.view(row) if row else None, st, [])
            if act.activity not in ("stopped", "done", "failed") or u.caps.restart:
                continue
            since = st.get("exited_seen")
            if grace and since is None:
                state.update(u.name, exited_seen=util.now())
                continue
            if grace and util.now() - since < 60:
                continue
            out.append(u)
    return out, skipped


def sweep(units: list[Unit]) -> list[str]:
    from .activity import Poll
    eligible, _ = _candidates(units, Poll.take(), True)
    out = []
    for u in eligible:
        try:
            with store.locked(store.lock_path(paths.unit_state(u.name))):
                fresh, _ = _candidates([u], Poll.take(), True)
                if fresh:
                    close(u, reason="exited")
                    out.append(u.name)
        except errors.AirshipError as e:
            if e.code not in ("unit_moving", "unit_not_found", "busy"):
                raise
    return out


def resume(ctx, id: str, *, as_name: str | None = None) -> Unit:
    from . import units
    rec = get(id)
    if not rec.resumable:
        raise errors.refused("history record has no resumable session", "not_adoptable")
    spec = UnitSpec.from_json(rec.spec or {})
    spec.name = as_name or rec.name
    spec.cwd = rec.cwd
    spec.cwd_strategy = "caller"
    spec.worktree = None
    spec.host = None
    spec.prompt = None
    spec.prompt_file = None
    spec.permission = None
    return units.start(ctx, spec, resume=rec.session_id)


def forget(id: str) -> None:
    file = paths.history_file(id)
    with store.locked(store.lock_path(file)):
        get(id)
        file.unlink()


def cmd_history_ls(ctx: Ctx, a: argparse.Namespace) -> dict:
    return {"records": [r.to_json() for r in records(a.limit, a.name)]}


def cmd_history_resume(ctx: Ctx, a: argparse.Namespace) -> dict:
    from .units import _start_result
    return _start_result(ctx, resume(ctx, a.id, as_name=a.as_))


def cmd_history_forget(ctx: Ctx, a: argparse.Namespace) -> dict:
    if ctx.dry_run:
        get(a.id)
    else:
        forget(a.id)
    return {"forgotten": a.id}


def cmd_reap(ctx: Ctx, a: argparse.Namespace) -> dict:
    from .units import list_units
    from .activity import Poll
    poll = Poll.take()
    poll.dry_run = ctx.dry_run
    eligible, skipped = _candidates(list_units(role=a.role, poll=poll), poll, False)
    if not ctx.dry_run:
        for u in eligible:
            close(u, reason="reaped")
    return {"reaped": [u.id for u in eligible], "skipped": skipped}
