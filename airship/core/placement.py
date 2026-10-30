"""Capacity checks and locked, expiring slot reservations."""

from __future__ import annotations


import copy
import uuid
from concurrent.futures import ThreadPoolExecutor

from .. import errors, inventory, paths, store, transport, util
from ..host import platform
from ..model import Capacity, Unit
from . import state


def _reservations():
    rows = store.read_json(paths.state_dir() / "reservations.json", []) or []
    return [r for r in (rows if isinstance(rows, list) else []) if isinstance(r, dict) and
            isinstance(r.get("expires"), (int, float)) and r["expires"] > util.now()]


def capacity(ctx, host: str) -> Capacity:
    h = inventory.get(ctx.cfg, host)
    if not inventory.is_local(ctx.cfg, h.id):
        env = transport.call(ctx.cfg, h.id, ["status", "--brief", "--json"])
        if not env.ok:
            raise errors.AirshipError.from_json(env.error, data=env.data)
        row = next((r for r in env.data.get("hosts", []) if r.get("id") == h.id), {})
        if not row.get("reachable", True):
            raise errors.unreachable(f"{h.id} is unreachable")
        cap = Capacity.from_json(row.get("capacity"))
        cap.mem_free_pct = row.get("metrics", {}).get("mem_free_pct", cap.mem_free_pct)
        cap.disk_free_gb = row.get("metrics", {}).get("disk_free_gb", cap.disk_free_gb)
        return cap
    from .units import list_units
    from .activity import Poll
    poll = getattr(ctx, "_airship_poll", None) or Poll.take()
    poll.dry_run = True
    live = []
    rows = {(r.socket, r.pane_id): r for r in poll.rows()}
    for u in list_units(poll=poll):
        row = rows.get((u.socket, u.pane_id))
        st = state.get(u.name) or {}
        alive = row and not row.pane_dead and st.get("state") != "stopped"
        if row and row.pane_pid != u.pane_pid:
            alive = False
        if alive or state.leased(u.name):
            live.append(u)
    reservations = _reservations()
    return Capacity(slots=h.slots, used=len(live), heavy_slots=h.heavy_slots,
                    heavy_used=sum(u.weight == "heavy" for u in live) + sum(r.get("weight") == "heavy" for r in reservations),
                    reserved=len(reservations),
                    occupants={"units_by_role": {role: [{"name": u.name, "weight": u.weight,
                                                         "in_place": u.in_place, "origin": u.origin}
                                                        for u in sorted(live, key=lambda u: u.name) if u.role == role]
                                                  for role in sorted({u.role for u in live})},
                               "reservations": reservations}, accepts=list(h.accepts), tags=list(h.tags),
                    min_free_pct=h.min_free_pct, min_disk_gb=h.min_disk_gb,
                    mem_free_pct=platform.mem_free_pct(), disk_free_gb=platform.disk_free_gb(str(paths.home())))


def fits(cap: Capacity, role: str, weight: str | None) -> str:
    if role not in cap.accepts:
        return f"role {role} not accepted"
    if cap.used + cap.reserved >= cap.slots:
        return "no free slots"
    if weight == "heavy" and cap.heavy_used >= cap.heavy_slots:
        return "no heavy slots"
    if cap.mem_free_pct is None or cap.mem_free_pct < cap.min_free_pct:
        return "free memory below minimum" if cap.mem_free_pct is not None else "free memory unknown"
    if cap.disk_free_gb is None or cap.disk_free_gb < cap.min_disk_gb:
        return "free disk below minimum" if cap.disk_free_gb is not None else "free disk unknown"
    return ""


def _remedy(ctx, role, why=""):
    if "not accepted" not in why:
        return "try --host auto, stop a unit, or raise host slots"
    try:
        accepting = [h.id for h in inventory.hosts(ctx.cfg) if role in h.accepts]
    except (errors.AirshipError, AttributeError):
        accepting = []
    where = f" (hosts accepting {role}: {', '.join(accepting)})" if accepting else ""
    return f"try --host auto{where}"


def _capacity_error(ctx, host, role, cap, why):
    message, hint = f"{host}: {why}", _remedy(ctx, role, why)
    if why == "no free slots":
        message = f"{host}: all {cap.slots} slots are in use"
        hint = (f"each running session takes a slot, idle or not: raise the limit with "
                f"`airship host set {host} --slots {max(cap.slots * 2, cap.slots + 4)}`, stop an idle unit, or try --host auto")
    return errors.no_capacity(message, hint=hint,
                              details={"host": host, "hosts": {host: why},
                                       "capacity": {host: cap.to_json()}})


def _score(cap, prefer, host):
    return (host in prefer, -prefer.index(host) if host in prefer else 0,
            cap.slots - cap.used - cap.reserved, cap.mem_free_pct or 0)


def place(ctx, role: str, weight: str | None, *, want: str | None = None, prefer: tuple[str, ...] | list[str] = (), need_tags: tuple[str, ...] | list[str] = ()) -> str:
    hosts = [inventory.get(ctx.cfg, want)] if want and want != "auto" else inventory.hosts(ctx.cfg)
    def check(h):
        try:
            c = capacity(ctx, h.id)
            why = fits(c, role, weight)
            missing = set(need_tags) - set(c.tags)
            return h.id, c, f"missing tags: {', '.join(sorted(missing))}" if missing else why
        except errors.AirshipError as e:
            return h.id, None, e.message
    with ThreadPoolExecutor(max_workers=max(1, len(hosts))) as pool:
        considered = list(pool.map(check, hosts))
    eligible = [(h, c) for h, c, why in considered if not why]
    if not eligible:
        raise errors.no_capacity("; ".join(f"{h}: {why}" for h, _, why in considered),
                                 hint=_remedy(ctx, role, " ".join(why for _, _, why in considered)),
                                 details={"hosts": {h: why for h, _, why in considered},
                                          "capacity": {h: c.to_json() for h, c, _ in considered if c is not None}})
    return max(eligible, key=lambda pair: _score(pair[1], prefer, pair[0]))[0]


def reserve(ctx, host: str, *, role: str, weight: str | None, name: str, ttl_s: int = 7200, move_id: str | None = None) -> dict:
    if not inventory.is_local(ctx.cfg, host):
        raise errors.refused("reserve must execute on the destination host", "not_managed")
    if ttl_s <= 0:
        raise errors.usage("reservation TTL must be positive", "invalid_value")
    with store.locked(paths.state_dir() / "placement.lock"):
        rows = _reservations()
        existing = next((r for r in rows if r.get("name") == name and r.get("move_id") == move_id), None)
        if existing:
            return existing
        cap = capacity(ctx, host)
        why = fits(cap, role, weight)
        if why:
            raise _capacity_error(ctx, host, role, cap, why)
        r = {"id": "r-" + uuid.uuid4().hex[:12], "name": name, "role": role,
             "weight": weight, "move_id": move_id, "created": util.now(), "expires": util.now() + ttl_s}
        store.write_json(paths.state_dir() / "reservations.json", rows + [r])
        return r


def release_reservation(ctx, host: str, reservation_id: str) -> None:
    if not inventory.is_local(ctx.cfg, host):
        raise errors.refused("release must execute on the destination host", "not_managed")
    with store.locked(paths.state_dir() / "placement.lock"):
        store.write_json(paths.state_dir() / "reservations.json", [r for r in _reservations() if r["id"] != reservation_id])


def plan_evacuation(units: list[Unit], caps: dict[str, Capacity], src: str, cfg) -> list[dict]:
    available = copy.deepcopy(caps)
    allowed = [h.id for h in inventory.hosts(cfg) if h.evacuate_target and h.id != src]
    out = []
    for u in sorted(units, key=lambda u: (u.weight != "heavy", u.name)):
        candidates = [(h, available[h]) for h in allowed if h in available and not fits(available[h], u.role, u.weight)]
        pick = max(candidates, key=lambda p: _score(p[1], (), p[0]))[0] if candidates else None
        if pick:
            available[pick].used += 1
            available[pick].heavy_used += u.weight == "heavy"
        out.append({"unit": u.id, "to": pick, "reason": "" if pick else "no host with room"})
    return out
