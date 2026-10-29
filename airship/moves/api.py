"""The moves surface used lazily by core and by status clients."""
from __future__ import annotations

from .. import paths, store, util
from ..core import state
from . import records



def _row(move_id):
    src, dst, drive = (records.load(move_id, s) or {} for s in records.SIDES)
    rec = src or dst or drive
    if not rec:
        return None
    outcome = (drive.get("error") or {}).get("kind") or (drive.get("result") or {}).get("outcome")
    if src.get("state") == "rolled_back":
        outcome = "rolled_back"
    elif src.get("state") == "released" and dst.get("state") in (None, "committed"):
        outcome = "done"
    elif dst.get("state") == "committed":
        outcome = "done"
    elif src.get("state") == "cancelled" and (src.get("error") or src.get("terminal_error")):
        outcome = "rolled_back"
    elif src.get("state") == "cancelled" or dst.get("state") in ("aborted", "expired"):
        outcome = "done"
    elif drive.get("done") and outcome not in ("frozen", "release_pending", "rolled_back"):
        outcome = "done"
    elif isinstance(rec.get("error"), dict) and rec["error"].get("kind") in ("frozen", "release_pending"):
        outcome = rec["error"]["kind"]
    elif (src.get("state") in (*records.PRE_FENCE, "committing", "rolling_back") or
          src.get("state") == "quiescing" and src.get("freeze_intent_at")) and not records.lease_live(src):
        outcome = "frozen"
    if rec.get("reconciled"):
        outcome = "done"
    visible = outcome if outcome in ("rolled_back", "frozen", "release_pending", "done") else "active"
    peer = src.get("to") if src else dst.get("source") if dst else drive.get("dst")
    err = rec.get("error") or rec.get("terminal_error") or drive.get("error")
    started = rec.get("started_at") or rec.get("created_at") or drive.get("started")
    if started is None and isinstance(rec.get("created"), (int, float)):
        started = rec["created"]
    return {"id": move_id, "move_id": move_id, "unit": rec.get("unit") or rec.get("name"),
            "role": "source" if src else "dest" if dst else "driver", "peer": peer,
            "phase": rec.get("last_step") or drive.get("phase"), "state": visible,
            "source_state": src.get("state"), "dest_state": dst.get("state"), "outcome": outcome,
            "from": src.get("source") or dst.get("source") or drive.get("src"),
            "to": src.get("to") or dst.get("to") or drive.get("dst"),
            "failed_phase": rec.get("failed_phase"), "error": err,
            "hint": rec.get("hint") or (err.get("hint") if isinstance(err, dict) else None),
            "warnings": rec.get("notes", []), "since": started, "started": started,
            "updated": rec.get("updated", 0)}


def unit_move_fields(name: str) -> dict:
    """{move, moved_from, moved_at, move_notes} for a unit's status row."""
    st = state.get(name) or {}
    out = {k: st[k] for k in ("moved_from", "moved_at", "move_notes") if st.get(k) is not None}
    lease = st.get("move") or {}
    move_id = lease.get("id") or lease.get("move_id")
    if not move_id and util.now() - st.get("move_failed_at", 0) < 600:
        move_id = st.get("move_failed")
    if move_id:
        row = _row(move_id)
        if row:
            out["move"] = {k: row[k] for k in ("id", "role", "phase", "peer", "state", "outcome", "failed_phase", "error", "hint", "warnings", "since")}
        else:
            out["move"] = {"id": move_id, "role": lease.get("role"), "phase": lease.get("phase"), "state": "active"}
    return out


def on_tick(ctx) -> list[dict]:
    """Move duties for the full tick (delegates to moves.gc)."""
    from . import gc
    actions = []
    for duty in (gc._reconcile, gc.auto_resume, gc.self_heal, gc.expire_reservations, gc.retention):
        try:
            actions.extend({"move_id": mid, "action": duty.__name__} for mid in duty(ctx))
        except Exception as exc:
            util.log(f"move {duty.__name__}: {util.one_line(exc)}")
            actions.append({"action": duty.__name__, "error": util.one_line(exc)})
    return actions


def host_moves(ctx) -> list[dict]:
    """In-flight and attention move records on this host (`move ls` shape)."""
    rows = [_row(mid) for mid in records._ids()]
    return [r for r in rows if r and r["state"] != "done" and
            (r["state"] != "rolled_back" or util.now() - r["updated"] < 600)]


def _exec_hold(unit):
    from . import hostops
    return hostops.exec_hold(unit)
