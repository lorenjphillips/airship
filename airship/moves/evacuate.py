"""Evacuation planning over preflight and capacity, and bounded parallel moves."""
from __future__ import annotations

import argparse
import copy
from concurrent.futures import ThreadPoolExecutor
import threading
from typing import TYPE_CHECKING

from .. import errors, inventory, transport
from ..core import placement, policy
from ..model import Capacity, Unit
from . import driver

if TYPE_CHECKING:
    from ..context import Ctx



def _split(value) -> list[str]:
    return value.split(",") if isinstance(value, str) else list(value or [])


def _args(target: str, to: str, opts: dict) -> argparse.Namespace:
    return argparse.Namespace(target=target, unit=target, to=to, when=opts.get("when", "idle"),
                              after_blockers=opts.get("after_blockers", False), leave=opts.get("leave"),
                              carry=opts.get("carry", "auto"), model=opts.get("model"), effort=opts.get("effort"),
                              ctx_limit=opts.get("ctx_limit"), rename=None, note=opts.get("note"),
                              strict=opts.get("strict", False), detach=False, fresh=opts.get("fresh", False))


def plan(ctx, host: str, opts: dict) -> list[dict]:
    host = inventory.get(ctx.cfg, host).id
    if "units" in opts:
        raw_units = opts["units"]
    else:
        response = transport.call(ctx.cfg, host, ["_move", "units", "--json"])
        if not response.ok:
            raise errors.AirshipError.from_json(response.error, data=response.data)
        raw_units = response.data.get("units", [])
    only = set(_split(opts.get("only")))
    selected = []
    for item in raw_units:
        raw = item.to_json() if isinstance(item, Unit) else dict(item)
        if not raw.get("alive", True) or raw.get("move") or raw.get("on_move") == "refuse":
            continue
        if only and raw.get("name") not in only and f"{host}:{raw.get('name')}" not in only:
            continue
        if raw.get("role") == "orchestrator" and not opts.get("include_orchestrators"):
            continue
        selected.append((Unit.from_json({**raw, "host": host}), raw))
    requested = {inventory.get(ctx.cfg, ref).id for ref in _split(opts.get("to")) if ref != "auto"}
    hosts = [h for h in inventory.hosts(ctx.cfg) if h.id != host and
             (h.id in requested if requested else h.evacuate_target)]
    caps = {}
    for h in hosts:
        try:
            cap = opts.get("capacities", {}).get(h.id)
            if cap is None:
                cap = placement.capacity(ctx, h.id)
            caps[h.id] = copy.deepcopy(cap if isinstance(cap, Capacity) else Capacity.from_json(cap))
        except errors.AirshipError:
            continue
    result = []
    planning_cfg = copy.deepcopy(ctx.cfg)
    if requested:
        for h in requested:
            planning_cfg.raw["hosts"][h]["evacuate_target"] = True
    for u, raw in sorted(selected, key=lambda pair: (pair[0].weight != "heavy", pair[0].name)):
        if "reports" in opts:
            report = opts["reports"].get(u.id, opts["reports"].get(u.name, {}))
        else:
            report = driver.cmd_move_check(ctx, _args(u.id, "all", opts))
        reports = report.get("hosts", report)
        candidates = {h: c for h, c in caps.items() if h in reports and reports[h].get("verdict", "fail") != "fail"}
        if raw.get("containers") or raw.get("owned_containers"):
            docker = {h: c for h, c in candidates.items() if "docker" in c.tags}
            if any(not placement.fits(c, u.role, u.weight) for c in docker.values()):
                candidates = docker
        one = placement.plan_evacuation([u], candidates, host, planning_cfg)[0]
        if one["to"]:
            caps[one["to"]].used += 1
            caps[one["to"]].heavy_used += u.weight == "heavy"
        elif len(inventory.hosts(ctx.cfg)) <= 1:
            one["reason"] = "single_host"
            one["hint"] = "moves need another host: airship host add"
        else:
            first = next((r.get("headline") for r in reports.values() if isinstance(r, dict) and r.get("verdict") == "fail" and r.get("headline")), None)
            if first:
                one["reason"] = first
        result.append(one)
    return result


def run(ctx, plan: list[dict], opts: dict) -> list[dict]:
    parallel = opts.get("parallel")
    if parallel is None:
        parallel = ctx.cfg.raw.get("moves", {}).get("parallel_per_dest", 2)
    if not isinstance(parallel, int) or parallel < 1:
        raise errors.usage("parallel must be positive", "invalid_value")
    semaphores = {p["to"]: threading.Semaphore(parallel) for p in plan if p.get("to")}
    def one(item):
        if not item.get("to"):
            return {**item, "exit": 3, "move_id": None, "outcome": "stays", "hint": item.get("reason")}
        with semaphores[item["to"]]:
            ctx.emit({"unit": item["unit"], "phase": "preflight", "msg": f"[{item['unit']}] moving to {item['to']}"})
            try:
                # The normal move driver reserves under the destination placement lock.
                moved = driver.cmd_move(ctx, _args(item["unit"], item["to"], opts))
                if moved.get("outcome") in (None, "in_progress") and moved.get("move_id"):
                    moved = driver.cmd_move_wait(ctx, argparse.Namespace(id=moved["move_id"], move_id=moved["move_id"], timeout=None))
                return {**item, "exit": 0, "move_id": moved.get("move_id"), "outcome": moved.get("outcome", "moved"), "hint": None}
            except errors.AirshipError as e:
                return {**item, "exit": e.exit_code, "move_id": e.details.get("move_id"),
                        "outcome": e.details.get("outcome", e.kind), "hint": e.hint or e.message}
    with ThreadPoolExecutor(max_workers=max(1, len(semaphores) * parallel)) as pool:
        return list(pool.map(one, plan))


def rollup(results: list[dict]) -> int:
    codes = {r.get("exit", 0) for r in results}
    return 0 if codes <= {0} else 11 if 11 in codes else 12 if 12 in codes else 8


def cmd_evacuate(ctx: Ctx, a: argparse.Namespace) -> dict:
    opts = vars(a).copy()
    if opts.get("when") == "now":
        policy.require_operator(ctx, opts.get("operator", False))
    planned = plan(ctx, a.source, opts)
    if ctx.dry_run or opts.get("dry_run"):
        return {"plan": planned, "units": planned, "dry_run": True}
    results = run(ctx, planned, opts)
    data = {"plan": planned, "units": results}
    code = rollup(results)
    if code:
        raise errors.AirshipError(errors.KIND_BY_EXIT[code], "some units did not evacuate", data=data)
    return data
