"""Unit state files `state/<unit>.json` (locked) and the move lease (00-architecture.md §5, moves.md §12.3).

The state file is authoritative; tmux pane options are a recoverable index of it. Every write is a
locked read-modify-write through `store.update_json`, so hooks, the tick, watchers, move jobs and
the CLI never lose each other's fields.
"""

from __future__ import annotations


import os
import hashlib
from typing import Callable

from .. import errors, paths, store, util
from ..model import UNIT_NAME_RE

# Host-level files that share `state/` with unit state; a unit may not take one of these names.
RESERVED_FILES = frozenset({"caps", "roster", "tools", "activity", "notified", "app_seen", "hosts",
                            "repo-trust", "reservations", "status-cache"})


def _path(name: str):
    if not isinstance(name, str) or not UNIT_NAME_RE.fullmatch(name):
        raise errors.usage(f"invalid unit name: {name!r}", "invalid_name")
    return paths.unit_state(name)


def get(name: str) -> dict | None:
    """The unit's state, or None."""
    st = store.read_json(_path(name), None)
    return st if isinstance(st, dict) and st else None


def mutate(name: str, fn: Callable[[dict], dict | None]) -> dict:
    """Locked read-modify-write. `fn` may mutate in place (return None) or return a new dict."""
    def apply(cur):
        cur = cur if isinstance(cur, dict) else {}
        previous = dict(cur)
        out = fn(cur)
        out = cur if out is None else out
        out.setdefault("name", name)
        out["updated"] = util.now()
        # Retain ownership before a later refresh or close removes this state.
        for source in (previous, out):
            sid, rt = source.get("session_id"), source.get("runtime")
            if sid and rt and not source.get("in_place"):
                key = hashlib.sha256(f"{name}\0{rt}\0{sid}".encode()).hexdigest()
                file = paths.transcript_refs() / (key + ".json")
                if not file.exists():
                    store.write_json(file, {"name": name, "runtime": rt, "session_id": sid,
                                            "dir": source.get("dir", ""), "host": source.get("host")})
        return out
    return store.update_json(_path(name), apply, default={})


def update(name: str, **kw) -> dict:
    """Locked merge of fields; returns the new state."""
    return mutate(name, lambda st: st.update(kw))


def delete(name: str) -> None:
    """Remove the state file (the lock file stays: removing a held lock would split holders)."""
    p = _path(name)
    with store.locked(store.lock_path(p)):
        try:
            os.unlink(p)
        except FileNotFoundError:
            pass


def rename(old: str, new: str) -> None:
    """Rename state atomically; refused when `new` already has state."""
    src, dst = _path(old), _path(new)
    first, second = sorted([src, dst], key=str)
    with store.locked(store.lock_path(first)), store.locked(store.lock_path(second)):
        if dst.exists():
            raise errors.refused(f"{new} already exists", "already_exists")
        st = store.read_json(src, None)
        if not isinstance(st, dict):
            raise errors.not_found(f"no unit {old}", "unit_not_found")
        st["name"] = new
        st["updated"] = util.now()
        store.write_json(dst, st)
        os.unlink(src)


def names() -> list[str]:
    """Every unit with a state file on this host."""
    d = paths.state_dir()
    if not d.is_dir():
        return []
    out = []
    for p in sorted(d.glob("*.json")):
        stem = p.stem
        if stem in RESERVED_FILES or not UNIT_NAME_RE.match(stem):
            continue
        st = store.read_json(p, None)
        if isinstance(st, dict) and st.get("name") == stem:
            out.append(stem)
    return out


def _mirror(st: dict, value: str | None) -> None:
    """Best effort: mirror the lease to `@airship_move` on a managed pane."""
    pane = st.get("pane_id")
    if not pane or st.get("in_place"):
        return
    try:
        from ..host import tmux
        tmux.managed().set_tags(pane, {"move": value})
    except Exception as e:  # the state file is authoritative; the tag is an index
        util.log(f"lease tag on {st.get('name')}: {util.one_line(e)}")


def lease(name: str, move_id: str, role: str, phase: str) -> dict:
    """Take or update the move lease (refused when another move holds it)."""
    def take(st: dict) -> None:
        if not st.get("role") and not st.get("pane_id"):
            raise errors.not_found(f"no unit {name}", "unit_not_found")
        cur = st.get("move") or {}
        claim = st.get("delivery_claim") or {}
        if not cur and claim and util.now_f() - claim.get("at", 0) < 120:
            raise errors.not_ready("input delivery is still in progress", "busy")
        if cur.get("move_id") and cur["move_id"] != move_id:
            raise errors.not_ready(f"{name} is leased by move {cur['move_id']}", "unit_moving",
                                   hint=f"airship move wait {cur['move_id']}",
                                   details={"move_id": cur["move_id"]})
        st["move"] = {"id": move_id, "move_id": move_id, "role": role, "phase": phase,
                      "since": cur.get("since") or util.now()}
    with store.locked(store.lock_path(_path(name))):
        fresh = not (get(name) or {}).get("move")
        st = mutate(name, take)
        if fresh:
            _mirror(st, move_id)
    return dict(st["move"])


def release_lease(name: str) -> None:
    """Clear the move lease."""
    with store.locked(store.lock_path(_path(name))):
        st = get(name)
        if not st or not st.get("move"):
            return
        def drop(s: dict) -> None:
            s.pop("move", None)
        _mirror(mutate(name, drop), None)


def leased(name: str) -> dict | None:
    """The current lease {move_id, role, phase, since}, or None."""
    mv = (get(name) or {}).get("move")
    if not isinstance(mv, dict) or not mv.get("move_id"):
        return None
    return {"move_id": mv["move_id"], "role": mv.get("role"), "phase": mv.get("phase"),
            "since": mv.get("since")}
