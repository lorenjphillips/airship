"""Tick recovery, reservation expiry and bounded recovery-artifact retention."""
from __future__ import annotations

import shutil

from .. import paths, util
from ..core import notify
from ..host import procs
from . import records



def auto_resume(ctx) -> list[str]:
    """Resume orphaned drivers; returns move ids."""
    if not records._options(ctx).get("auto_resume", True):
        return []
    from . import driver
    resumed = []
    for mid in records._ids("drive"):
        with records.move_lock(mid):
            rec = records.load(mid, "drive") or {}
            # Frozen/release-pending are interrupted outcomes, rather than completed moves.
            if rec.get("done") and not rec.get("finalize_pending") and (rec.get("error") or {}).get("kind") not in ("frozen", "release_pending", "unreachable", "internal"):
                continue
            if records._job_running(mid, "drive") or (rec.get("pid") and procs.pid_alive(rec["pid"])):
                continue
            rec.pop("done", None)
            driver._spawn(ctx, rec)
            resumed.append(mid)
    return resumed


def self_heal(ctx) -> list[str]:
    """Roll back frozen sources whose driver vanished before the fence."""
    from . import hostops, driver
    healed = []
    grace = float(records._options(ctx).get("self_heal_min", 30)) * 60
    for mid in records._ids("src"):
        with records.move_lock(mid):
            rec = records.load(mid, "src") or {}
            beat = (rec.get("driver") or {}).get("beat") or rec.get("frozen_at") or rec.get("updated", util.now())
            if util.now() - beat < grace:
                continue
            if rec.get("state") in records.PRE_FENCE or rec.get("state") == "quiescing" and rec.get("freeze_intent_at"):
                try:
                    hostops.run_op(ctx, "rollback", mid, {})
                except Exception as exc:
                    util.log(f"move self-heal {mid}: {util.one_line(exc)}")
                    continue
                notify.emit("move", "Move rolled back", f"{rec.get('name')} resumed on {ctx.host_id}",
                            unit=rec.get("name"), host=ctx.host_id, fingerprint=f"self-heal:{mid}")
                healed.append(mid)
            elif rec.get("state") == "committing":
                notify.emit("move", "Move frozen", f"Resume with airship move resume {mid} --take-over",
                            unit=rec.get("name"), host=ctx.host_id, fingerprint=f"frozen:{mid}")
                # Starting a controller relay locally is safe; the recovery table decides.
                cache = {"id": mid, "src": rec.get("source", ctx.host_id), "dst": rec["to"],
                         "unit": rec["name"], "spec": rec["spec"], "opts": rec.get("opts", {}),
                         "started": rec.get("created_at") or rec.get("created"), "take_over": True}
                if not records._job_running(mid, "drive"):
                    driver._spawn(ctx, cache)
    return healed


def expire_reservations(ctx) -> list[str]:
    """Expire destination reservations past their TTL."""
    from . import hostops
    expired = []
    ttl = int(records._options(ctx).get("reservation_ttl_s", 7200))
    for mid in records._ids("dst"):
        with records.move_lock(mid):
            rec = records.load(mid, "dst") or {}
            if rec.get("state") not in ("reserved", "staged", "prepared"):
                continue
            if util.now() < rec.get("expires_at", rec.get("updated", util.now()) + ttl):
                continue
            if any(records._job_running(mid, op) for op in ("prepare", "commit")):
                continue
            try:
                hostops.run_op(ctx, "abort", mid, {"expire": True})
            except Exception as exc:
                util.log(f"move expire {mid}: {util.one_line(exc)}")
                continue
            expired.append(mid)
    return expired


def retention(ctx) -> list[str]:
    """Delete retained bundles and records past `retain_days`."""
    from ..repo.git import git
    removed = []
    age = float(records._options(ctx).get("retain_days", 7)) * 86400
    for mid in records._ids():
        with records.move_lock(mid):
            src = records.load(mid, "src") or {}
            dst = records.load(mid, "dst") or {}
            drive = records.load(mid, "drive") or {}
            if (src.get("forced_dest_down") or drive.get("forced_dest_down")) and not (src.get("reconciled") or drive.get("reconciled")):
                continue
            if src and not src.get("reconciled") and src.get("state") not in records.SRC_TERMINAL:
                continue
            if dst and not dst.get("reconciled") and dst.get("state") not in records.DST_TERMINAL:
                continue
            if not src and not dst and not drive.get("done"):
                continue
            if (drive.get("error") or {}).get("kind") in ("frozen", "release_pending"):
                continue
            updated = max((r.get("updated", 0) for r in (src, dst, drive)), default=0)
            if util.now() - updated < age or any(records._job_running(mid, op) for op in ("drive", "export", "prepare", "commit")):
                continue
            ws = src.get("manifest", {}).get("workspace", {})
            backup = src.get("backup_ref") or ws
            repo, head = backup.get("repo"), backup.get("head")
            if isinstance(repo, str) and head:
                # Supplying the expected old value protects a ref changed by the operator.
                result = git(repo, "update-ref", "-d", f"refs/airship/moves/{mid}", head)
                if not result.ok:
                    util.log(f"retention kept recovery ref for {mid}: {util.one_line(result.err)}")
                    continue
            shutil.rmtree(paths.moves_dir() / "retained" / mid, ignore_errors=True)
            shutil.rmtree(paths.move_file(mid, ""), ignore_errors=True)
            shutil.rmtree(paths.move_file(mid, ".partial"), ignore_errors=True)
            shutil.rmtree(paths.move_file(mid, ".decisions"), ignore_errors=True)
            shutil.rmtree(paths.move_file(mid, ".salvage"), ignore_errors=True)
            for side in records.SIDES:
                paths.move_file(mid, f".{side}.json").unlink(missing_ok=True)
            paths.move_file(mid, ".events.jsonl").unlink(missing_ok=True)
            for op in ("drive", "export", "prepare", "commit"):
                paths.move_file(mid, f".{op}.log").unlink(missing_ok=True)
            # Never unlink lock inodes: another process may still have an open fd.
            removed.append(mid)
    return removed


def _reconcile(ctx) -> list[str]:
    from ..core import decisions
    from .. import store
    from . import driver
    completed = []
    for mid in records._ids():
        src = records.load(mid, "src") or {}
        cache = records.load(mid, "drive") or {}
        if not (src.get("forced_dest_down") or cache.get("forced_dest_down")) or src.get("reconciled") or cache.get("reconciled"):
            continue
        try:
            cache = driver._discover(ctx, mid)
            src = driver._show_side(ctx, cache["src"], "src", mid) or {}
            if src.get("state") != "rolled_back" or src.get("reconciled"):
                continue
            dst = driver._show_side(ctx, cache["dst"], "dst", mid) or {}
            if dst.get("state") in ("verified", "live", "committed"):
                driver._notify_anomaly(ctx, cache, src, dst, reconcile=True)
        except Exception as exc:
            util.log(f"move reconciliation probe {mid}: {util.one_line(exc)}")
    for file in sorted(paths.decisions_dir().glob("d-*.json")):
        decision = store.read_json(file, {})
        if decision.get("asker") != {"kind": "core", "label": "moves"} or decision.get("status") != "answered" or decision.get("delivered"):
            continue
        mid = decision.get("context", "")
        try:
            paths.move_file(mid, ".lock")
            cache = driver._discover(ctx, mid)
            src = driver._show_side(ctx, cache["src"], "src", mid)
            if not src or not src.get("forced_dest_down"):
                continue
            answer = decision.get("answer", "")
            keep = next((h for h in (cache["src"], cache["dst"]) if answer == f"Keep {h}"), None)
            if not keep:
                continue
            loser = cache["dst"] if keep == cache["src"] else cache["src"]
            args = {"reconcile": {"decision": decision, "keep": keep, "source_record": src}}
            driver._call(ctx, loser, "finalize", mid, args)
            driver._call(ctx, keep, "finalize", mid, args)
            with records.move_lock(mid):
                drive = records.load(mid, "drive")
                if drive:
                    drive["reconciled"] = {"keep": keep, "decision": decision["id"], "at": util.now()}
                    records.save(mid, "drive", drive)
            decisions.mark_delivered(decision["id"], "tick")
            completed.append(mid)
        except Exception as exc:
            util.log(f"move reconciliation {mid}: {util.one_line(exc)}")
    return completed
