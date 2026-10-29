"""Inventory resolution and canonical per-host documents."""
from __future__ import annotations

import copy
import time
from typing import TYPE_CHECKING

from . import VERSION, config, errors, paths, store
from .model import HostConfig




def self_id(cfg=None) -> str:
    return (cfg or config.load()).self_id


def _routable_ids(cfg) -> list[str]:
    """All command targets, excluding a remote controller with no inbound SSH route."""
    controller = (store.read_json(paths.host_file(), {}).get("controller")
                  if cfg.implicit else cfg.self_id)
    return [h.id for h in hosts(cfg)
            if h.id == cfg.self_id or h.id != controller or h.ssh]


def hosts(cfg) -> list[HostConfig]:
    result = []
    for hid, raw in cfg.raw.get("hosts", {"local": {}}).items():
        entry = config._merge(config.HOST_DEFAULTS, raw)
        entry["id"] = hid
        entry["label"] = entry.get("label") or hid
        entry["worktree_root"] = entry.get("worktree_root") or (str(paths.worktrees_dir()) if hid == cfg.self_id else "~/.airship/worktrees")
        entry["overlays"] = {key: copy.deepcopy(raw[key]) for key in config.OVERLAYS if key in raw}
        if "permission_mode" in raw:
            entry["permissions"] = {"mode": raw["permission_mode"]}
        result.append(HostConfig.from_json(entry))
    return result


def get(cfg, ref: str) -> HostConfig:
    entries = hosts(cfg)
    exact = next((h for h in entries if h.id == ref), None)
    if exact:
        return exact
    matches = [h for h in entries if ref in (h.label, h.ssh)]
    if len(matches) > 1:
        raise errors.ambiguous(f"ambiguous host: {ref}", [h.id for h in matches])
    if not matches:
        raise errors.not_found(f"host not found: {ref}", "host_not_found")
    return matches[0]


def parse_target(s: str, cfg, default_host: str | None = None) -> tuple[str | None, str]:
    if ":" in s:
        prefix, rest = s.split(":", 1)
        if not rest:
            raise errors.usage("empty target", "invalid_ref")
        try:
            return get(cfg, prefix).id, rest
        except errors.AirshipError as exc:
            if exc.code == "host_not_found" and rest.startswith("%"):
                return default_host, s
            raise
    return default_host, s


def is_local(cfg, host_id: str) -> bool:
    return get(cfg, host_id).id == self_id(cfg)


def host_doc(cfg, host_id: str) -> dict:
    host = get(cfg, host_id)
    own = host.to_json()
    own = {k: v for k, v in own.items() if v is not None}
    own.pop("id", None)
    own.pop("overlays", None)
    for key in config.OVERLAYS:
        own.pop(key, None)
    inventory = {}
    keys = ("ssh", "label", "accepts", "tags", "slots", "heavy_slots", "min_free_pct", "min_disk_gb", "evacuate_target")
    for peer in hosts(cfg):
        if peer.id != host.id:
            row = peer.to_json()
            inventory[peer.id] = {k: row[k] for k in keys if row[k] is not None}
            inventory[peer.id]["permission_mode"] = peer.mode
    settings = config.resolved(cfg, host.id)
    for key in ("self", "hosts", "version"):
        settings.pop(key, None)
    doc = {"schema": "airship/host/v1", "self": host.id, "controller": cfg.self_id,
           "pushed_at": int(time.time()), "airship_version": VERSION,
           "host": own, "inventory": inventory, "settings": settings}
    doc["digest"] = config._digest(doc)
    return doc
