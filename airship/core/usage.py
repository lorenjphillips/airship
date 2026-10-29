"""Read-only host usage aggregation through runtime adapters."""
from __future__ import annotations

from .. import runtimes
from . import state, history


def host_usage(ctx) -> dict:
    sessions = [state.get(name) for name in state.names()]
    sessions.extend({"name": record.name, "runtime": record.runtime, "session_id": record.session_id,
                     "dir": record.cwd} for record in history.records() if not record.moved_to)
    sessions = [session for session in sessions if session and session.get("runtime")]
    runtime_names = list(dict.fromkeys([*runtimes.names(), *(session["runtime"] for session in sessions)]))
    accounts, units, seen = [], [], set()
    for name in runtime_names:
        selected = [session for session in sessions if session["runtime"] == name]
        snapshot = runtimes.get(name).usage(selected)
        accounts.extend({"runtime": name, **account} for account in snapshot.get("accounts", []))
        for session in selected:
            identity = (name, session.get("session_id"))
            if identity[1] and identity in seen:
                continue
            seen.add(identity)
            total = snapshot.get("sessions", {}).get(session.get("session_id")) or {}
            units.append({"unit": session["name"], "runtime": name, "session_id": session.get("session_id"),
                          "tokens": total.get("tokens"), "observed_at": total.get("observed_at")})
    known = [unit["tokens"] for unit in units if unit["tokens"] is not None]
    observations = [row["observed_at"] for row in [*accounts, *units] if row.get("observed_at") is not None]
    return {"id": ctx.host_id, "accounts": accounts, "units": units,
            "tokens": sum(known) if known else None, "tokens_complete": bool(units) and len(known) == len(units),
            "scope": "retained_sessions", "observed_at": max(observations) if observations else None}


def cmd_usage(ctx, a) -> dict:
    return {"hosts": [host_usage(ctx)]}
