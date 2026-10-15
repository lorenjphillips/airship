"""Move records: state machines, transitions, per-move lock, driver lease, events (moves.md §5).

Each host keeps its side of a move under `moves/`: `<id>.src.json` on the source, `<id>.dst.json`
on the destination, `<id>.drive.json` (a rebuildable cache) on the driver. Records change only
through `transition`, which refuses every edge the state machines below do not list.
"""

from __future__ import annotations

import contextlib
import fcntl
import hashlib
import json
import os
import platform
import secrets
import time
from pathlib import Path
from typing import Iterator

from .. import errors, paths, store, util
from ..host import procs


SRC_STATES = ("leased", "quiescing", "frozen", "snapshotted", "committing", "released", "cancelled", "rolling_back", "rolled_back")
DST_STATES = ("reserved", "staged", "prepared", "starting", "verified", "live", "committed", "aborted", "expired")
DRIVER_PHASES = ("preflight", "reserve", "quiesce", "freeze", "snapshot", "transfer", "prepare", "fence", "start", "verify", "go", "release", "finalize")

SIDES = ("src", "dst", "drive")

# moves.md §5.2 / §5.3. `committing → rolling_back` is additionally guarded in `transition`.
SRC_EDGES: dict[str, tuple[str, ...]] = {
    "leased": ("quiescing", "cancelled"),
    "quiescing": ("frozen", "cancelled"),
    "frozen": ("snapshotted", "rolling_back"),
    "snapshotted": ("committing", "rolling_back"),
    "committing": ("released", "rolling_back"),
    "rolling_back": ("rolled_back",),
}
DST_EDGES: dict[str, tuple[str, ...]] = {
    "reserved": ("staged", "aborted", "expired"),
    "staged": ("prepared", "aborted", "expired"),
    "prepared": ("starting", "aborted", "expired"),
    "starting": ("verified", "aborted"),
    "verified": ("live",),
    "live": ("committed",),
}
SRC_TERMINAL = ("released", "cancelled", "rolled_back")
DST_TERMINAL = ("committed", "aborted", "expired")
PRE_FENCE = ("frozen", "snapshotted")

LEASE_TTL_S = 120
BEAT_S = 20
MANIFEST = "manifest.json"


def new_id(unit: str, now: int | None = None) -> str:
    """`mv-<UTC yyyymmddThhmmss>-<unit[:32]>-<4 hex>`."""
    stamp = time.strftime("%Y%m%dT%H%M%S", time.gmtime(util.now() if now is None else now))
    name = util.safe_name(unit, limit=32, fallback="unit")[:32]
    return f"mv-{stamp}-{name}-{secrets.token_hex(2)}"


def _path(move_id: str, side: str) -> Path:
    if side not in SIDES:
        raise errors.usage(f"invalid move record side: {side!r}")
    return paths.move_file(move_id, f".{side}.json")


def _ensure_dir() -> Path:
    d = paths.moves_dir()
    d.mkdir(parents=True, exist_ok=True)
    with contextlib.suppress(OSError):
        os.chmod(d, 0o700)
    return d


def load(move_id: str, side: str) -> dict | None:
    """The `src` or `dst` record on this host."""
    rec = store.read_json(_path(move_id, side), None)
    return rec if isinstance(rec, dict) else None


def save(move_id: str, side: str, rec: dict) -> None:
    """fsync'd write of a record."""
    _ensure_dir()
    with move_lock(move_id):
        rec["updated"] = util.now()
        store.write_json(_path(move_id, side), rec)


def _new(move_id: str, side: str, state: str, **fields) -> dict:
    rec = {"id": move_id, "side": side, "state": state, "created": util.now(),
           "updated": util.now(), "phases": [], "notes": [], "events": 0}
    rec.update(fields)
    return rec


def transition(rec: dict, to: str) -> dict:
    """Move a record to state `to`; raises on an illegal edge."""
    side = rec.get("side")
    edges = SRC_EDGES if side == "src" else DST_EDGES if side == "dst" else None
    cur = rec.get("state")
    if edges is None:
        raise errors.internal(f"record {rec.get('id')} has no side")
    if to not in edges.get(cur, ()):
        raise errors.refused(f"move {rec.get('id')}: {side} record cannot go {cur} → {to}",
                             "past_freeze" if side == "src" and to == "cancelled" else "preflight_failed",
                             details={"state": cur, "to": to, "illegal_edge": True})
    if side == "src" and cur == "committing" and to == "rolling_back" \
            and not (rec.get("dest_abort_confirmed") or rec.get("forced_dest_down")):
        raise errors.refused(f"move {rec.get('id')}: past the fence, rollback needs the "
                             "destination's abort confirmed (or --dest-down)", "past_freeze",
                             details={"state": cur, "to": to, "illegal_edge": True})
    rec["state"] = to
    rec["state_at"] = util.now()
    return rec


def _fault(phase: str) -> None:
    """Deterministic host-job failures, enabled only by the test runtime switch."""
    if os.environ.get("AIRSHIP_TEST") != "1":
        return
    for value in os.environ.get("AIRSHIP_MOVE_FAULT", "").split(","):
        step, _, kind = value.partition(":")
        if step == phase and kind in ("fail", "refuse"):
            message = f"injected move {phase} {kind}"
            raise errors.refused(message, "preflight_failed") if kind == "refuse" else errors.internal(message)


def _phase(rec: dict, name: str) -> dict:
    """Record that driver phase `name` started (once per phase)."""
    if name not in DRIVER_PHASES:
        raise errors.internal(f"unknown move phase {name!r}")
    if not rec.get("phases") or rec["phases"][-1][0] != name:
        rec.setdefault("phases", []).append([name, util.now()])
    rec["last_step"] = name
    return rec


@contextlib.contextmanager
def move_lock(move_id: str):
    """Context manager holding `moves/<id>.lock`."""
    _ensure_dir()
    with store.locked(paths.move_file(move_id, ".lock")):
        yield


def _node() -> str:
    return platform.node()


def take_lease(rec: dict, host: str, pid: int, *, take_over: bool = False) -> dict:
    """Claim the driver lease (in_progress move_lease_held when held)."""
    cur = rec.get("driver") or {}
    mine = cur.get("host") == host and cur.get("pid") == pid
    if cur and not mine and not take_over and lease_live(rec):
        raise errors.AirshipError(
            "in_progress", f"move {rec.get('id')} is being driven by {cur.get('host')} (pid {cur.get('pid')})",
            code="move_lease_held", hint=f"airship move wait {rec.get('id')}",
            details={"move_id": rec.get("id"), "driver": cur})
    rec["driver"] = {"host": host, "pid": pid, "node": _node(), "beat": util.now()}
    return rec


def lease_live(rec: dict, now: int | None = None) -> bool:
    """True when the driver's beat is younger than 120 s and its pid is alive."""
    d = rec.get("driver") or {}
    if d.get("beat") is None:
        return False
    if (util.now() if now is None else now) - int(d["beat"]) >= LEASE_TTL_S:
        return False
    if d.get("node") == _node() and d.get("pid"):
        return procs.pid_alive(int(d["pid"]))
    return True


def append_event(move_id: str, ev: dict) -> None:
    """Append to `<id>.events.jsonl`."""
    _ensure_dir()
    line = {"ts": util.now(), "host": "", "phase": "", "status": "info", "msg": ""}
    line.update(ev)
    store.append_jsonl(paths.move_file(move_id, ".events.jsonl"), line)


def _events(move_id: str, limit: int | None = None) -> list[dict]:
    return store.read_jsonl(paths.move_file(move_id, ".events.jsonl"), limit=limit)


def _ids(side: str | None = None) -> list[str]:
    """Move ids with a record (of `side`, or any side) on this host, oldest first."""
    d = paths.moves_dir()
    if not d.is_dir():
        return []
    sides = (side,) if side else SIDES
    out = set()
    for p in d.iterdir():
        for s in sides:
            suffix = f".{s}.json"
            if p.name.endswith(suffix):
                out.add(p.name[: -len(suffix)])
    return sorted(out)


# ---------------------------------------------------------------------------------------------
# Detached job locks: a job holds `<id>.<op>.job` for its lifetime, so "is the job running" is a
# non-blocking lock probe (immune to pid reuse).


@contextlib.contextmanager
def _job_lock(move_id: str, op: str) -> Iterator[bool]:
    _ensure_dir()
    fd = os.open(paths.move_file(move_id, f".{op}.job"), os.O_RDWR | os.O_CREAT, 0o600)
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError:
            yield False
            return
        try:
            yield True
        finally:
            fcntl.flock(fd, fcntl.LOCK_UN)
    finally:
        os.close(fd)


def _job_running(move_id: str, op: str) -> bool:
    if not paths.move_file(move_id, f".{op}.job").exists():
        return False
    with _job_lock(move_id, op) as got:
        return not got


# ---------------------------------------------------------------------------------------------
# Bundle manifest (v1): every file's sha256 is listed in the manifest, which is written last; its
# own sha256 travels in the source record and is passed to `recv` by the driver.


def _bundle_files(root: Path) -> list[str]:
    out = []
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames.sort()
        for f in sorted(filenames):
            p = Path(dirpath) / f
            if p.is_symlink() or not p.is_file():
                continue
            rel = str(p.relative_to(root))
            if rel != MANIFEST:
                out.append(rel)
    return out


def _write_manifest(bundle_dir: str | os.PathLike, manifest: dict) -> str:
    """Hash every bundle file into `manifest.files`, write `manifest.json` last; returns its sha256."""
    root = Path(bundle_dir)
    # The manifest is the durable completion marker, so its payload must land first.
    for rel in _bundle_files(root):
        with (root / rel).open("rb") as fh:
            os.fsync(fh.fileno())
    for directory in sorted((p for p in root.rglob("*") if p.is_dir()),
                            key=lambda p: len(p.parts), reverse=True):
        store._fsync_dir(directory)
    store._fsync_dir(root)
    manifest = dict(manifest)
    manifest["version"] = 1
    manifest["files"] = [{"path": rel, "sha256": util.sha256_file(root / rel),
                          "mode": format((root / rel).stat().st_mode & 0o777, "04o"),
                          "bytes": (root / rel).stat().st_size} for rel in _bundle_files(root)]
    store.write_json(root / MANIFEST, manifest)
    return util.sha256_file(root / MANIFEST)


def _verify_bundle(bundle_dir: str | os.PathLike, manifest_sha: str | None) -> tuple[dict | None, list[str]]:
    """(manifest, problems). Problems list every missing, extra or corrupted file."""
    root = Path(bundle_dir)
    mpath = root / MANIFEST
    if not mpath.is_file():
        return None, ["manifest.json missing"]
    problems = []
    if manifest_sha and util.sha256_file(mpath) != manifest_sha:
        problems.append("manifest.json sha256 mismatch")
    manifest = store.read_json(mpath, None)
    if not isinstance(manifest, dict):
        return None, problems + ["manifest.json unreadable"]
    if manifest.get("version") != 1:
        problems.append("unsupported bundle manifest version")
    table = manifest.get("files")
    modes = manifest.get("file_modes", {})
    listed = {}
    if not isinstance(modes, dict):
        return manifest, problems + ["invalid manifest file modes"]
    if isinstance(table, list):
        for entry in table:
            if not isinstance(entry, dict) or not isinstance(entry.get("path"), str) or entry["path"] in listed:
                return manifest, problems + ["invalid manifest file table"]
            rel = entry["path"]
            listed[rel] = entry.get("sha256")
            try:
                if "mode" in entry:
                    modes[rel] = int(entry["mode"], 8)
            except (TypeError, ValueError):
                return manifest, problems + ["invalid manifest file mode"]
    elif isinstance(table, dict):
        # Read records from an interrupted earlier installation without weakening new writes.
        listed = table
    else:
        return manifest, problems + ["invalid manifest file table"]
    if not isinstance(modes, dict):
        return manifest, problems + ["invalid manifest file modes"]
    if any(p.is_symlink() for p in root.rglob("*")):
        problems.append("bundle contains a symlink")
    present = set(_bundle_files(root))
    for rel, sha in sorted(listed.items(), key=lambda item: str(item[0])):
        if not isinstance(rel, str) or Path(rel).is_absolute() or ".." in Path(rel).parts or not isinstance(sha, str):
            problems.append("invalid manifest file entry")
            continue
        if rel not in present:
            problems.append(f"{rel}: missing")
        elif util.sha256_file(root / rel) != sha:
            problems.append(f"{rel}: sha256 mismatch")
        elif rel in modes and (root / rel).stat().st_mode & 0o777 != modes[rel]:
            problems.append(f"{rel}: mode mismatch")
    for rel in sorted(present - set(listed)):
        problems.append(f"{rel}: not in manifest")
    if not manifest.get("source_stopped_at"):
        problems.append("manifest has no source_stopped_at: the source was not confirmed stopped")
    return manifest, problems


def _next_action(src: str | None, dst: str | None) -> str:
    """The recovery table. Unreachability is handled after the transport window."""
    if src in ("leased", "quiescing"):
        if dst in (None, "reserved"):
            return "export"
        return "cancel" if dst in ("aborted", "expired") else "anomaly"
    if src in ("frozen", "snapshotted"):
        if dst in (None, "reserved"):
            return "snapshot" if src == "frozen" else "transfer"
        if dst in ("staged", "prepared"):
            return "prepare" if dst == "staged" else "fence"
        if dst == "starting":
            return "abort_rollback"
        return "rollback" if dst in ("aborted", "expired") else "anomaly"
    if src == "committing":
        if dst in (None, "reserved"):
            return "abort_rollback"
        if dst in ("staged", "prepared"):
            return "prepare" if dst == "staged" else "commit"
        if dst == "starting":
            return "commit"
        if dst in ("verified", "live", "committed"):
            return "commit" if dst == "verified" else "release"
        return "rollback" if dst in ("aborted", "expired") else "anomaly"
    if src == "released":
        if dst == "committed":
            return "done"
        return "finalize" if dst in (None, "reserved", "verified", "live") else "anomaly"
    if src == "rolling_back":
        return "rollback"
    if src == "rolled_back":
        if dst in (None, "aborted", "expired"):
            return "done"
        return "reconcile" if dst in ("verified", "live") else "anomaly" if dst == "committed" else "abort"
    if src == "cancelled":
        return "done" if dst in (None, "aborted", "expired") else "abort" if dst == "reserved" else "anomaly"
    return "anomaly"


def _options(ctx) -> dict:
    from ..config import DEFAULTS
    raw = getattr(ctx.cfg, "raw", ctx.cfg)
    if not isinstance(raw, dict):
        return {}
    result = {**DEFAULTS["moves"], **raw.get("moves", {}),
              **raw.get("hosts", {}).get(ctx.host_id, {}).get("moves", {})}
    for key in result:
        value = os.environ.get("AIRSHIP_MOVE_" + key.upper())
        if value is not None:
            try:
                result[key] = json.loads(value)
            except ValueError as exc:
                raise errors.usage(f"invalid move override: {key}", "invalid_value") from exc
    return result


def _renew(rec: dict, driver: dict | None = None) -> None:
    if driver:
        current = rec.get("driver") or {}
        same = all(current.get(k) == driver.get(k) for k in ("host", "pid"))
        if not same:
            take_lease(rec, driver["host"], int(driver["pid"]), take_over=bool(driver.get("take_over")))
        else:
            current["beat"] = util.now()
        # This operation executes on S, while the driver's pid belongs to its own node.
        # Old callers without a node get a conservative TTL-only lease.
        if driver.get("node"):
            rec["driver"]["node"] = driver["node"]
        else:
            rec["driver"].pop("node", None)
    if rec.get("side") == "dst":
        rec["expires_at"] = util.now() + int(rec.get("ttl_s", 7200))
