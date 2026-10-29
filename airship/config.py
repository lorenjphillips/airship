"""Controller config, worker settings and atomic host-document pushes."""
from __future__ import annotations

import copy
import getpass
import hashlib
import json
import math
import os
import re
from urllib.parse import urlsplit
from dataclasses import dataclass, field
from pathlib import Path
from typing import TYPE_CHECKING, Any

from . import VERSION, errors, paths, store, util
from .model import HOST_ID_RE, IMPLICIT_HOST, PERMISSION_MODES, PERMISSION_LABELS, ROLES

if TYPE_CHECKING:
    import argparse
    from .context import Ctx

CONFIG_VERSION = 1
PROTECTED_KEY_PATTERNS = ("hosts.*.permissions", "hosts.*.permissions.*")
OVERLAYS = ("models", "context", "tiers", "notify", "moves", "providers")
DEFAULTS = {
    "version": 1, "self": "local", "framework": "default", "framework_settings": {},
    "framework_overrides": {}, "defaults": {"orchestrator_runtime": "claude",
    "lane_runtime": "codex", "agent_runtime": "claude"},
    "providers": {},
    "models": {rt: {**{role: {"model": None, "effort": None} for role in ("default", *ROLES)},
                    "windows": {}, "extra": []} for rt in ("claude", "codex")},
    "context": {"claude": {"limit": None, "limit_pct": 70},
                "codex": {"limit": None, "limit_pct": None}}, "tiers": {},
    "decisions": {"max_open": 5, "max_open_external": 20, "keep_days": 90},
    "notify": {"desktop": "auto", "command": None, "command_level": "normal"},
    "tick": {"every_minutes": 10, "fast_seconds": 60, "restart_after_minutes": 30,
             "max_restarts": 3}, "history": {"keep": 60},
    "tmux": {"socket": "airship", "watch": ["default"], "history_limit": 50000,
             "capture_budget": 40},
    "moves": {"idle_wait_s": 14400, "verify_s": 90, "transport_window_s": 600,
              "install_timeout_s": 900, "max_carry_mb": 500, "warn_carry_mb": 100,
              "max_file_mb": 10, "carry_ignored": True, "max_history_mb": 2000,
              "disk_floor_gb": 5, "retain_days": 7, "reservation_ttl_s": 7200,
              "self_heal_min": 30, "auto_resume": True, "parallel_per_dest": 2},
    "hosts": {"local": {}},
}
HOST_DEFAULTS = {"slots": 2, "heavy_slots": 1, "min_free_pct": 10, "min_disk_gb": 5.0,
                 "accepts": list(ROLES), "tags": [], "evacuate_target": True,
                 "permissions": {"mode": "ask"}, "repos": {}, "extra_path": []}
HOST_KEYS = set(HOST_DEFAULTS) | set(OVERLAYS) | {"ssh", "label", "python", "worktree_root"}

@dataclass(slots=True)
class Config:
    raw: dict[str, Any] = field(default_factory=lambda: {"self": IMPLICIT_HOST,
                                                         "hosts": {IMPLICIT_HOST: {}}})
    path: str | None = None
    implicit: bool = True
    errors: list[str] = field(default_factory=list)

    @property
    def self_id(self) -> str:
        return str(self.raw.get("self") or IMPLICIT_HOST)




def _test_services_disabled() -> bool:
    """Test processes must never register jobs in the host user's service domain."""
    return os.environ.get("AIRSHIP_TEST") == "1" or os.environ.get("AIRSHIP_TEST_NO_SERVICES") == "1"


def _merge(base, overlay):
    out = copy.deepcopy(base)
    for key, value in overlay.items():
        out[key] = _merge(out[key], value) if isinstance(out.get(key), dict) and isinstance(value, dict) else copy.deepcopy(value)
    return out


def _read(path):
    try:
        return json.loads(Path(path).read_text(encoding="utf-8"))
    except json.JSONDecodeError as exc:
        raise errors.usage(str(exc), "config_invalid", details={"path": str(path), "line": exc.lineno, "key": None}) from exc
    except (OSError, UnicodeError) as exc:
        raise errors.usage(str(exc), "config_invalid", details={"path": str(path), "line": None, "key": None}) from exc


def load(path: str | None = None) -> Config:
    p = Path(path) if path is not None else paths.config_file()
    if not p.exists():
        if path is None and paths.host_file().exists():
            doc = _read(paths.host_file())
            _validate_host_doc(doc, identity=False)
            raw = copy.deepcopy(doc["settings"])
            raw.update(self=doc["self"], hosts=copy.deepcopy(doc["inventory"]))
            raw["hosts"][doc["self"]] = copy.deepcopy(doc["host"])
            for entry in raw["hosts"].values():
                if "permission_mode" in entry:
                    entry["permissions"] = {"mode": entry.pop("permission_mode")}
            return Config(raw=raw, path=str(paths.host_file()), implicit=True)
        return Config(path=str(p))
    raw = _read(p)
    problems = validate(raw)
    if problems:
        code = "config_version" if isinstance(raw, dict) and type(raw.get("version")) is int and raw["version"] > 1 else "config_invalid"
        raise errors.usage("; ".join(problems), code, details={"path": str(p), "line": None, "key": problems[0].split(":")[0]})
    return Config(raw=raw, path=str(p), implicit=False)


def _controller(cfg):
    if paths.host_file().exists() and not paths.config_file().exists():
        controller = store.read_json(paths.host_file(), {}).get("controller", "controller")
        entry = cfg.raw.get("hosts", {}).get(controller, {})
        name = entry.get("label") or controller
        location = f"controller {name} ({controller})" if name != controller else f"controller {name}"
        if controller == "local":
            location = "controller machine holding config.json (legacy id: local)"
        if entry.get("ssh"):
            location += f" via SSH alias {entry['ssh']}"
        else:
            location += "; no inbound SSH route is configured"
        raise errors.refused("configuration changes require the controller", "not_controller",
                             hint=f"run this command on the {location}")


def save(cfg: Config, path: str | None = None) -> None:
    _controller(cfg)
    problems = validate(cfg.raw)
    if problems:
        raise errors.usage("; ".join(problems), "config_invalid")
    p = Path(path) if path else paths.config_file()
    def minimal(raw, defaults):
        out = {}
        for key, value in raw.items():
            if key in ("hosts", "self") or key not in defaults:
                out[key] = copy.deepcopy(value)
            elif isinstance(value, dict) and isinstance(defaults[key], dict):
                remaining = minimal(value, defaults[key])
                if remaining:
                    out[key] = remaining
            elif value != defaults[key]:
                out[key] = copy.deepcopy(value)
        return out
    authored = minimal(cfg.raw, DEFAULTS)
    with store.locked(store.lock_path(p)):
        store.write_json(p, authored)
    cfg.raw = authored
    cfg.path, cfg.implicit = str(p), False


def validate(raw: dict) -> list[str]:
    problems = []
    def bad(key, message):
        problems.append(f"{key}: {message}")
    def mapping(value, key):
        if not isinstance(value, dict):
            bad(key, "must be an object")
            return False
        return True
    def check(value, template, key):
        if value is None and key.startswith("context.") and key.endswith((".limit", ".limit_pct")):
            return
        if key == "notify.desktop":
            return  # Validated below as boolean or "auto".
        if value is None and template is None:
            return
        if isinstance(template, dict):
            if mapping(value, key):
                for k, v in value.items():
                    if k in template:
                        check(v, template[k], f"{key}.{k}".strip("."))
        elif isinstance(template, list):
            if not isinstance(value, list) or any(not isinstance(v, str) for v in value):
                bad(key, "must be an array of strings")
        elif type(template) is bool:
            if type(value) is not bool:
                bad(key, "must be a boolean")
        elif type(template) is int:
            if type(value) is not int or value < 0:
                bad(key, "must be a nonnegative integer")
        elif type(template) is float:
            if type(value) not in (int, float) or not math.isfinite(value) or value < 0:
                bad(key, "must be a nonnegative number")
        elif isinstance(template, str) and not isinstance(value, str):
            bad(key, "must be a string")
    if not mapping(raw, "config"):
        return problems
    check(raw, DEFAULTS, "")
    for provider, record in (raw.get("providers") or {}).items() if isinstance(raw.get("providers", {}), dict) else []:
        try:
            validate_provider(provider, record)
        except errors.AirshipError:
            bad("providers." + provider, "invalid provider record; use airship providers add")
    if "operator" in raw and (not isinstance(raw["operator"], str) or len(raw["operator"]) > 40):
        bad("operator", "must be a string of at most 40 characters")
    def host_id(value, key):
        if not isinstance(value, str) or not HOST_ID_RE.fullmatch(value) or value in ("auto", "all"):
            bad(key, "invalid host id")
    if "self" in raw:
        host_id(raw["self"], "self")
    if type(raw.get("version", 1)) is int and raw.get("version", 1) != 1:
        bad("version", "unsupported config major")
    if "hosts" not in raw and raw.get("self", "local") != "local":
        bad("self", "must name an inventory host")
    if isinstance(raw.get("hosts"), dict):
        for hid, entry in raw["hosts"].items():
            key = f"hosts.{hid}"
            host_id(hid, key)
            if not mapping(entry, key):
                continue
            check(entry, HOST_DEFAULTS, key)
            for k in ("ssh", "label", "python", "worktree_root"):
                if k in entry and (not isinstance(entry[k], str) or not entry[k]):
                    bad(f"{key}.{k}", "must be a nonempty string")
            if "ssh" in entry and isinstance(entry["ssh"], str) and (entry["ssh"].startswith("-") or any(c.isspace() or ord(c) < 32 for c in entry["ssh"])):
                bad(f"{key}.ssh", "invalid ssh alias")
            if isinstance(entry.get("label"), str) and len(entry["label"]) > 32:
                bad(f"{key}.label", "at most 32 characters")
            if isinstance(entry.get("min_free_pct"), int) and entry["min_free_pct"] > 90:
                bad(f"{key}.min_free_pct", "must be between 0 and 90")
            if "min_disk_gb" in entry and (type(entry["min_disk_gb"]) not in (int, float) or entry["min_disk_gb"] < 0):
                bad(f"{key}.min_disk_gb", "must be nonnegative")
            if isinstance(entry.get("accepts"), list) and any(r not in ROLES for r in entry["accepts"]):
                bad(f"{key}.accepts", "invalid role")
            permissions = entry.get("permissions", {})
            if isinstance(permissions, dict) and permissions.get("mode", "ask") not in PERMISSION_MODES:
                bad(f"{key}.permissions.mode", "invalid mode")
            for overlay in OVERLAYS:
                if overlay in entry:
                    for e in validate({overlay: entry[overlay]}):
                        problems.append(f"{key}.{e}")
            if isinstance(entry.get("repos"), dict) and any(not isinstance(v, str) for v in entry["repos"].values()):
                bad(f"{key}.repos", "paths must be strings")
        if isinstance(raw.get("self"), str) and raw["self"] not in raw["hosts"]:
            bad("self", "must name an inventory host")
    runtimes = ("claude", "codex", "stub") if os.environ.get("AIRSHIP_TEST") == "1" else ("claude", "codex")
    if isinstance(raw.get("defaults"), dict):
        for k, v in raw["defaults"].items():
            if k in DEFAULTS["defaults"] and v not in runtimes:
                bad(f"defaults.{k}", "unsupported runtime")
    for key in ("models", "context", "tiers"):
        if key in raw and not isinstance(raw[key], dict):
            continue
        for rt, values in raw.get(key, {}).items():
            if not mapping(values, f"{key}.{rt}"):
                continue
            if key == "context":
                for k, v in values.items():
                    if k in ("limit", "limit_pct") and v is not None and (type(v) not in (int, float) or not math.isfinite(v) or v <= 0 or (k == "limit_pct" and v > 100)):
                        bad(f"context.{rt}.{k}", "invalid context limit")
            if key == "tiers":
                for runtime, record in values.items():
                    if mapping(record, f"tiers.{rt}.{runtime}"):
                        for k, v in record.items():
                            if k in ("model", "effort", "provider") and v is not None and not isinstance(v, str):
                                bad(f"tiers.{rt}.{runtime}.{k}", "must be string or null")
            if key == "models":
                for role, record in values.items():
                    if role == "extra":
                        check(record, [], f"models.{rt}.extra")
                    elif mapping(record, f"models.{rt}.{role}"):
                        for k, v in record.items():
                            if role == "windows":
                                if type(v) is not int or v <= 0:
                                    bad(f"models.{rt}.windows.{k}", "must be positive integer")
                            elif k in ("model", "effort", "provider") and v is not None and not isinstance(v, str):
                                bad(f"models.{rt}.{role}.{k}", "must be string or null")
    notify = raw.get("notify", {})
    if isinstance(notify, dict):
        if "desktop" in notify and not (type(notify["desktop"]) is bool or notify["desktop"] == "auto"):
            bad("notify.desktop", "must be auto or boolean")
        if notify.get("command") is not None:
            check(notify["command"], [], "notify.command")
        if notify.get("command_level", "normal") not in ("quiet", "normal", "urgent"):
            bad("notify.command_level", "invalid level")
    for section, keys in (("tick", ("every_minutes", "fast_seconds")),):
        if isinstance(raw.get(section), dict):
            for key in keys:
                if raw[section].get(key) == 0:
                    bad(f"{section}.{key}", "must be positive")
    if isinstance(raw.get("hosts"), dict) and not raw["hosts"]:
        bad("hosts", "must include the current host")
    return problems


def _key_parts(key):
    parts = key.split(".")
    if parts[0] == "hosts" and len(parts) >= 4:
        if parts[2] == "repos":
            return parts[:3] + [".".join(parts[3:])]
        if parts[2] in OVERLAYS:
            return parts[:2] + _key_parts(".".join(parts[2:]))
    if parts[0] == "models" and len(parts) >= 4 and parts[2] == "windows":
        return parts[:3] + [".".join(parts[3:])]
    if parts[0] == "framework_settings" and len(parts) >= 2:
        return parts[:1] + [".".join(parts[1:])]
    return parts


def _lookup(raw, key):
    value = raw
    for part in _key_parts(key):
        if not isinstance(value, dict) or part not in value:
            raise errors.usage(f"unknown config key: {key}", "unknown_key")
        value = value[part]
    return copy.deepcopy(value)


def get(cfg: Config, key: str) -> Any:
    return _lookup(resolved(cfg), key)


def _known(key):
    parts = key.split(".")
    if not all(parts):
        return False
    if parts[0] == "hosts":
        if len(parts) <= 2:
            return True
        if parts[2] in OVERLAYS:
            return _known(".".join(parts[2:]))
        return parts[2] in HOST_KEYS and (len(parts) == 3 or parts[2] == "repos" and len(parts) >= 4 or parts[2] == "permissions" and len(parts) == 4 and parts[3] in ("mode", "changed_at", "changed_by", "previous"))
    if parts[0] in ("operator",):
        return len(parts) == 1
    if parts[0] not in DEFAULTS:
        return False
    if len(parts) == 1 or parts[0] in ("framework_settings", "framework_overrides"):
        return True
    if parts[0] == "providers":
        return len(parts) <= 2 or parts[2] in ("id", "name", "base_url", "wire_api", "headers", "models")
    if parts[0] in ("models", "context"):
        if parts[1] not in ("claude", "codex", "stub"):
            return False
        if len(parts) == 2:
            return True
        if parts[0] == "context":
            return len(parts) == 3 and parts[2] in ("limit", "limit_pct")
        if parts[2] == "windows":
            return len(parts) >= 3
        if parts[2] == "extra":
            return len(parts) == 3
        return parts[2] in ("default", *ROLES) and (len(parts) == 3 or len(parts) == 4 and parts[3] in ("model", "effort", "provider"))
    if parts[0] == "tiers":
        return len(parts) <= 2 or parts[2] in ("claude", "codex", "stub") and (len(parts) == 3 or len(parts) == 4 and parts[3] in ("model", "effort", "provider"))
    return len(parts) == 2 and parts[1] in DEFAULTS[parts[0]]


def _unknown(raw, prefix=""):
    found = []
    for key, value in raw.items():
        dotted = f"{prefix}.{key}" if prefix else key
        if not _known(dotted):
            found.append(dotted)
        elif isinstance(value, dict):
            found.extend(_unknown(value, dotted))
    return found


def _mutate(cfg, key, value=None, remove=False):
    _controller(cfg)
    if not _known(key):
        raise errors.usage(f"unknown config key: {key}", "unknown_key")
    candidate = copy.deepcopy(cfg.raw)
    parts = _key_parts(key)
    if parts[0] == "hosts" and len(parts) >= 3 and parts[2] == "permissions":
        raise errors.refused("permission keys are protected", "protected_key", hint=f"airship host set {parts[1]} --permissions …")
    node = candidate
    for part in parts[:-1]:
        if not isinstance(node.get(part, {}), dict):
            raise errors.usage(f"{part} is not an object", "invalid_value")
        node = node.setdefault(part, {})
    if remove:
        node.pop(parts[-1], None)
    else:
        node[parts[-1]] = copy.deepcopy(value)
    if parts[0] == "hosts":
        before = {h: v.get("permissions", {}) for h, v in cfg.raw.get("hosts", {}).items() if isinstance(v, dict)}
        after = {h: v.get("permissions", {}) for h, v in candidate.get("hosts", {}).items() if isinstance(v, dict)} if isinstance(candidate.get("hosts"), dict) else {}
        if any(before.get(h, {}) != after.get(h, {}) for h in before.keys() | after.keys()):
            raise errors.refused("permission keys are protected", "protected_key", hint="airship host set <id> --permissions …")
    unknown = set(_unknown(candidate)) - set(_unknown(cfg.raw))
    if unknown:
        raise errors.usage("unknown config key: " + sorted(unknown)[0], "unknown_key")
    problems = validate(candidate)
    if problems:
        raise errors.usage("; ".join(problems), "invalid_value")
    cfg.raw = candidate


def set_(cfg: Config, key: str, value: Any) -> None:
    _mutate(cfg, key, value)


def unset(cfg: Config, key: str) -> None:
    _mutate(cfg, key, remove=True)


def resolved(cfg: Config, host_id: str | None = None) -> dict:
    base = copy.deepcopy(DEFAULTS)
    base["operator"] = getpass.getuser()[:40]
    result = _merge(base, cfg.raw)
    if "hosts" in cfg.raw:
        result["hosts"] = copy.deepcopy(cfg.raw["hosts"])
    hid = host_id or cfg.self_id
    for key in OVERLAYS:
        overlay = result["hosts"].get(hid, {}).get(key, {})
        result[key] = _merge(result[key], overlay)
    if os.environ.get("AIRSHIP_FRAMEWORK"):
        result["framework"] = os.environ["AIRSHIP_FRAMEWORK"]
    if os.environ.get("AIRSHIP_TMUX_SOCKET"):
        result["tmux"]["socket"] = os.environ["AIRSHIP_TMUX_SOCKET"]
    elif (paths.home().resolve() != (Path.home() / ".airship").resolve()
          and "socket" not in cfg.raw.get("tmux", {})):
        # A second installation must not own the first installation's server.
        result["tmux"]["socket"] = "airship-" + hashlib.sha256(
            str(paths.home().resolve()).encode()).hexdigest()[:12]
    for key in result["moves"]:
        value = os.environ.get("AIRSHIP_MOVE_" + key.upper())
        if value is not None:
            try:
                value = json.loads(value)
            except ValueError:
                raise errors.usage(f"invalid move override: {key}", "invalid_value")
            result["moves"][key] = value
    problems = validate({"moves": result["moves"]})
    if problems:
        raise errors.usage("; ".join(problems), "invalid_value")
    return result


def _digest(doc):
    data = {k: doc[k] for k in ("host", "inventory", "settings")}
    return "sha256:" + hashlib.sha256(json.dumps(data, sort_keys=True, separators=(",", ":"), ensure_ascii=True).encode()).hexdigest()


def _validate_host_doc(doc, identity=True):
    if not isinstance(doc, dict) or doc.get("schema") != "airship/host/v1":
        raise errors.usage("invalid host document schema", "config_invalid")
    for key in ("host", "inventory", "settings"):
        if not isinstance(doc.get(key), dict):
            raise errors.usage(f"host document needs {key}", "config_invalid")
    if not isinstance(doc.get("self"), str) or not HOST_ID_RE.fullmatch(doc["self"]) or doc["self"] in ("all", "auto"):
        raise errors.usage("invalid host identity", "config_invalid")
    if doc.get("digest") != _digest(doc):
        raise errors.usage("host document digest mismatch", "config_invalid")
    version = str(doc.get("airship_version", "0"))
    try:
        newer = int(version.split(".")[0]) > int(VERSION.split(".")[0])
    except ValueError:
        raise errors.usage("invalid host version", "config_invalid")
    if newer:
        raise errors.refused("host document requires a newer CLI", "version_skew", hint="airship host deploy " + doc["self"])
    if identity:
        old = store.read_json(paths.host_file(), {})
        # Only the controller may replace its own obsolete implicit identity.
        renaming_controller = (old.get("self") == old.get("controller") == "local"
                               and doc.get("self") == doc.get("controller")
                               and paths.config_file().exists()
                               and load().self_id == doc["self"])
        if old.get("self") and old["self"] != doc["self"] and not renaming_controller:
            raise errors.usage("host identity mismatch", "config_invalid")
    peers = copy.deepcopy(doc["inventory"])
    for peer in peers.values():
        if isinstance(peer, dict) and "permission_mode" in peer:
            peer["permissions"] = {"mode": peer.pop("permission_mode")}
    peers[doc["self"]] = doc["host"]
    problems = validate({**doc["settings"], "self": doc["self"], "hosts": peers})
    if problems:
        raise errors.usage("; ".join(problems), "config_invalid")


def _apply(doc, *, caller=None):
    # Scheduler updates take tick.lock; controller migration takes it before
    # host.json.lock too. Never wait for a tick while holding the host lock.
    with store.locked(paths.state_dir() / "tick.lock"), store.locked(store.lock_path(paths.host_file())):
        _validate_host_doc(doc)
        old = store.read_json(paths.host_file(), {})
        if caller and caller.managed and ("permission_mode" in doc["host"] or
                old.get("host", {}).get("permissions", {"mode": "ask"}) != doc["host"].get("permissions", {"mode": "ask"})):
            raise errors.refused("units cannot change permissions", "operator_only")
        tick = doc["settings"].get("tick", DEFAULTS["tick"])
        if old and old.get("settings", {}).get("tick") != tick:
            from .host import scheduler
            if scheduler.status().get("installed"):
                scheduler.install({tick["fast_seconds"]: [*paths.self_argv(), "tick", "--fast"], tick["every_minutes"] * 60: [*paths.self_argv(), "tick"]})
        store.write_json(paths.host_file(), doc)
        previous = old.get("host", {}).get("permissions", {}).get("mode", "ask")
        mode = doc["host"].get("permissions", {}).get("mode", "ask")
        event = None
        if previous != mode:
            store.append_jsonl(paths.audit_file(), {"ts": doc["pushed_at"], "command": "config push",
                "caller": {"kind": "external", "host": doc.get("controller", doc["self"]), "source": "forwarded", "client": "cli"},
                "host": doc["self"], "result": "ok", "from": previous, "to": mode,
                "args": {"action": "permissions.change"}})
            at = doc["host"].get("permissions", {}).get("changed_at", doc["pushed_at"])
            event = util._record_notification({"ts": at, "host": doc["self"],
                "type": "permission_changed", "level": "normal", "title": "Host permissions changed",
                "body": f"{PERMISSION_LABELS[previous]} → {PERMISSION_LABELS[mode]}", "unit": None, "key": f"perm:{doc['self']}:{at}",
                "data": {"previous": previous, "mode": mode}})
        return {"applied": True, "digest": doc["digest"], "previous_digest": old.get("digest"),
                "permission_change": {"from": previous, "to": mode,
                    "apply": doc.get("permissions_apply") or "next-restart", "event": event} if previous != mode else None}


def _push(cfg, selected=None, permissions_apply=None):
    from . import inventory, transport
    _controller(cfg)
    ids = selected if selected is not None else [h.id for h in inventory.hosts(cfg)]
    pushed, stale = [], []
    for hid in ids:
        doc = inventory.host_doc(cfg, hid)
        if permissions_apply:
            doc["permissions_apply"] = permissions_apply
            doc["digest"] = _digest(doc)
        try:
            if inventory.is_local(cfg, hid):
                if transport.local_dispatch() is None:
                    _apply(doc)
                    ok = True
                else:
                    ok = transport._local(cfg, hid, ["_host", "apply"], input=json.dumps(doc)).ok
            else:
                ok = transport.call(cfg, hid, ["_host", "apply"], input=json.dumps(doc)).ok
        except (errors.AirshipError, OSError):
            ok = False
        (pushed if ok else stale).append(hid)
        def record(current):
            current[hid] = {"pushed_at": doc["pushed_at"] if ok else current.get(hid, {}).get("pushed_at"), "digest": doc["digest"], "stale": not ok}
        store.update_json(paths.state_dir() / "hosts.json", record)
    return {"pushed": pushed, "stale": stale}


def _partial(result):
    if result["stale"]:
        raise errors.AirshipError("partial", "some hosts need a config push", code="stale_hosts", data=result)
    return result


def _raw_config():
    p = paths.config_file() if paths.config_file().exists() else paths.host_file()
    if not p.exists():
        return Config().raw
    return _read(p)


def cmd_config_get(ctx: Ctx, a: argparse.Namespace) -> dict:
    if getattr(a, "raw", False):
        p = paths.config_file() if paths.config_file().exists() else paths.host_file()
        ctx.raw_output = p.read_text() if p.exists() else json.dumps(Config().raw)
        return {"config": _raw_config()} if p.exists() and _valid_json(p) else {"config": {}}
    cfg = ctx.cfg
    if getattr(a, "host", None):
        from . import inventory
        inventory.get(cfg, a.host)
    data = resolved(cfg, getattr(a, "host", None)) if getattr(a, "resolved", False) else cfg.raw
    for key in _unknown(cfg.raw):
        ctx.warn("unknown_config_key", f"unknown config key: {key}")
    if not getattr(a, "key", None):
        return {"config": data}
    return {"key": a.key, "value": _lookup(data if getattr(a, "resolved", False) else resolved(cfg), a.key), "source": "config" if a.key.split(".")[0] in cfg.raw else "default"}


def _valid_json(p):
    try:
        json.loads(p.read_text())
        return True
    except ValueError:
        return False


def _edit_command(ctx, a, remove=False):
    cfg = ctx.cfg
    _controller(cfg)
    from . import inventory
    hid = getattr(a, "host", None)
    if hid == "all":
        hid = None
    if hid:
        hid = inventory.get(cfg, hid).id
        if a.key.split(".")[0] not in OVERLAYS:
            raise errors.usage("this key has no host overlay", "unknown_key")
    key = f"hosts.{hid}.{a.key}" if hid else a.key
    if ctx.dry_run:
        cfg = copy.deepcopy(cfg)
        try:
            previous = get(cfg, key)
        except errors.AirshipError:
            previous = None
        if remove:
            unset(cfg, key)
            value = None
        else:
            try:
                value = json.loads(a.value)
            except ValueError:
                value = a.value
            set_(cfg, key, value)
        return {"key": key, "value": value, "previous": previous, "dry_run": True,
                "would_push": [hid] if hid else [h.id for h in inventory.hosts(cfg)]}
    with store.locked(store.lock_path(paths.config_file())):
        if paths.config_file().exists():
            cfg = load()
        try:
            previous = get(cfg, key)
        except errors.AirshipError:
            previous = None
        if remove:
            unset(cfg, key)
            value = None
        else:
            try:
                value = json.loads(a.value)
            except ValueError:
                value = a.value
            set_(cfg, key, value)
        save(cfg)
        ctx.set("cfg", cfg)
    if not remove and isinstance(value, str) and a.key.endswith(".model"):
        from . import transport
        parts = a.key.split(".")
        runtime = parts[1] if parts[0] == "models" else parts[2] if parts[0] == "tiers" else None
        if runtime:
            for host in [hid] if hid else [entry.id for entry in inventory.hosts(cfg)]:
                result = transport.call(cfg, host, ["models", "ls", "--runtime", runtime])
                if result.ok:
                    rows = (result.data or {}).get("hosts", [])
                    listed = [model.get("id") for row in rows for model in row.get("runtimes", {}).get(runtime, {}).get("models", [])
                              if model.get("sources") != ["config"]]
                    if value not in listed:
                        ctx.warn("model_unverified", f"{value} not in {runtime} roster on {host}")
    return _partial({"key": key, "value": value, "previous": previous, **_push(cfg, [hid] if hid else None)})


def cmd_config_set(ctx: Ctx, a: argparse.Namespace) -> dict:
    return _edit_command(ctx, a)


def cmd_config_unset(ctx: Ctx, a: argparse.Namespace) -> dict:
    return _edit_command(ctx, a, True)


def cmd_config_push(ctx: Ctx, a: argparse.Namespace) -> dict:
    from . import inventory
    hid = getattr(a, "host", None)
    _controller(ctx.cfg)
    if ctx.dry_run:
        return {"would_push": [inventory.get(ctx.cfg, hid).id] if hid and hid != "all"
                else [h.id for h in inventory.hosts(ctx.cfg)], "dry_run": True}
    return _partial(_push(ctx.cfg, [inventory.get(ctx.cfg, hid).id] if hid and hid != "all" else None,
                          getattr(a, "permissions_apply", None)))


def cmd_config_validate(ctx: Ctx, a: argparse.Namespace) -> dict:
    try:
        raw = _raw_config()
        issues = validate(raw)
        problems = [{"path": str(paths.config_file()), "line": None, "key": e.split(":")[0], "message": e} for e in issues]
    except errors.AirshipError as exc:
        problems = [{**exc.details, "message": exc.message}]
    return {"valid": not problems, "errors": problems}


def cmd__host_apply(ctx: Ctx, a: argparse.Namespace) -> dict:
    source = ctx.stdin
    if source is None:
        raise errors.usage("host document required on stdin", "config_invalid")
    try:
        doc = json.loads(source.read())
    except (ValueError, UnicodeError) as exc:
        raise errors.usage("invalid host document JSON", "config_invalid") from exc
    return _apply(doc, caller=ctx.caller)


def validate_provider(provider: str, record: dict) -> None:
    from .secrets import validate_id
    validate_id(provider)
    if not isinstance(record, dict) or set(record) - {"id", "name", "base_url", "wire_api", "headers", "models"}:
        raise errors.usage("invalid provider record; secrets belong in the host credential store", "invalid_provider")
    if record.get("id", provider) != provider or not isinstance(record.get("name"), str) or not 1 <= len(record["name"]) <= 80:
        raise errors.usage("provider needs an id and display name", "invalid_provider")
    url = record.get("base_url")
    try:
        parsed = urlsplit(url) if isinstance(url, str) else None
        valid = parsed and parsed.scheme in ("https", "http") and parsed.hostname and parsed.port != 0
        valid = valid and not (parsed.username or parsed.password or parsed.query or parsed.fragment)
    except ValueError:
        valid = False
    if not valid or any(c.isspace() or ord(c) < 32 for c in url or ""):
        raise errors.usage("base URL must be HTTP(S), without credentials, query or fragment", "invalid_provider")
    if record.get("wire_api", "responses") not in ("chat", "responses"):
        raise errors.usage("wire API must be chat or responses", "invalid_provider")
    headers = record.get("headers", {})
    if not isinstance(headers, dict):
        raise errors.usage("headers must be an object", "invalid_provider")
    for name, value in headers.items():
        if not re.fullmatch(r"[A-Za-z0-9-]+", name) or re.search(r"auth|key|token|secret|cookie", name, re.I):
            raise errors.usage("extra headers must be nonsecret metadata", "invalid_provider")
        if not isinstance(value, str) or any(ord(c) < 32 or ord(c) > 126 for c in value):
            raise errors.usage("invalid extra header value", "invalid_provider")
    models = record.get("models", [])
    if not isinstance(models, list) or any(not isinstance(m, str) or not m or len(m) > 200 or any(ord(c) < 32 for c in m) for m in models):
        raise errors.usage("models must be a list of model ids", "invalid_provider")
