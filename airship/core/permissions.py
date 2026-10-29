"""Permission modes, typed confirmation, apply planning and drift."""
from __future__ import annotations


import argparse
from typing import TYPE_CHECKING

from .. import config, errors, inventory, paths, store, transport, util
from ..model import APPLY_MODES, PERMISSION_MODES, PERMISSION_LABELS, Unit
from . import notify, policy, state

if TYPE_CHECKING:
    from ..context import Ctx


def _mode(host):
    if isinstance(host, str):
        mode = host
    elif isinstance(host, dict):
        mode = (host.get("permissions") or host).get("mode", "ask")
    else:
        mode = host.mode
    if mode not in PERMISSION_MODES:
        raise errors.usage("invalid permission mode", "invalid_value")
    return mode


def effective_mode(host, unit_request: str | None) -> str:
    mode = _mode(host)
    request = _mode(unit_request) if unit_request else mode
    if PERMISSION_MODES.index(request) > PERMISSION_MODES.index(mode):
        raise errors.refused("unit permissions exceed host policy", "permissions_exceed_host")
    return request


def resolve_launch(host, unit_request: str | None, allow: dict, access: str | None = None) -> tuple[str, dict]:
    """Resolve role narrowing once, before adapters translate the launch decision.

    An explicit exec access request remains a unit restriction on every host.
    Read-only launches use ask semantics in both runtimes.
    """
    mode = effective_mode(host, unit_request)
    # Narrowing applies to ask/auto launches only; an unattended launch keeps just the
    # extra writable dirs (they only widen).
    resolved = dict(allow) if mode != "unattended" else (
        {"write_dirs": list(allow["write_dirs"])} if allow.get("write_dirs") else {})
    if access is not None:
        if access not in ("read", "write"):
            raise errors.usage("invalid access", "invalid_value")
        if access == "write" and resolved.get("access") == "read":
            raise errors.refused("exec cannot widen the role's access", "permissions_exceed_host")
        resolved["access"] = access
    if resolved.get("access") == "read":
        mode = "ask"
    return mode, resolved


def confirm_phrase(mode: str, host: str) -> str:
    return f"{mode} {host}"


def change(ctx, host: str, mode: str, confirm: str | None, apply: str | None) -> dict:
    from . import units
    try:
        if ctx.caller.managed:
            raise errors.refused("permission changes are operator only", "operator_only")
        cfg = ctx.cfg
        if paths.host_file().exists() and not paths.config_file().exists():
            raise errors.refused("configuration changes require the controller", "not_controller")
        target = inventory.get(cfg, host)
        previous = _mode(target)
        mode = _mode(mode)
        local = inventory.is_local(cfg, host)
        local_units = units.list_units() if local else []
        if not local:
            observed = transport.call(cfg, host, ["ls", "--json"])
            if observed.ok:
                for doc in (observed.data or {}).get("units", []):
                    local_units.append(Unit.from_json({**doc, "permission": (doc.get("permissions") or {}).get("mode", previous)}))
        plan = plan_apply(local_units, previous, mode, apply)
        result = {"host": host, "from": previous, "to": mode, **plan,
                  "undo": ["airship", "host", "set", host, "--permissions", previous],
                  "policy_stale": False}
        if ctx.dry_run:
            return {**result, "affected_units": [u.name for u in local_units]}
        if PERMISSION_MODES.index(mode) > PERMISSION_MODES.index(previous) and confirm != confirm_phrase(mode, host):
            raise errors.confirmation_required("loosening permissions needs typed confirmation", confirm_phrase(mode, host),
                                               details={"from": previous, "to": mode,
                                                        "affected_units": plan["will_restart"],
                                                        "explanation": "new sessions use the host permission policy",
                                                        "undo": f"airship host set {host} --permissions {previous}"})
        if mode == previous:
            return result
        record = {"mode": mode, "changed_at": util.now(), "changed_by": f"operator ({ctx.caller.client})", "previous": previous}
        with store.locked(store.lock_path(paths.config_file())):
            raw = store.read_json(paths.config_file(), cfg.raw)
            current = inventory.get(config.Config(raw=raw, implicit=False), host).mode
            if current != previous:
                raise errors.not_ready("host permissions changed before this update", "busy",
                                       hint="Retry the permission change against the current host policy.")
            raw.setdefault("hosts", {}).setdefault(host, {})["permissions"] = record
            updated = config.Config(raw=raw, implicit=False)
            config.save(updated)
            cfg.raw = raw
        policy.audit(ctx, "host set", {"host": host, "from": previous, "to": mode}, "ok")
        notify.emit("permission_changed", f"{host} permissions changed", f"{PERMISSION_LABELS[mode]} by operator via {ctx.caller.client}",
                    host=host, fingerprint=f"{host}:{record['changed_at']}")
        try:
            config.cmd_config_push(ctx, argparse.Namespace(host=host, permissions_apply=plan["apply"]))
        except errors.AirshipError as e:
            result["policy_stale"] = True
            raise errors.AirshipError("partial", "permission policy push failed", data=result,
                                     details={"host": host, "error": e.to_json()}) from e
        if local:
            ctx.set("host", inventory.get(cfg, host))
            _apply_pending(ctx, local_units, previous, mode, plan["apply"])
        return result
    except errors.AirshipError as e:
        policy.audit(ctx, "host set", {"host": host, "to": mode}, e.code)
        raise



def _apply_pending(ctx, local_units, previous, mode, apply=None):
    """Host-push integration: persist pending policy and apply immediate restarts."""
    from . import units
    plan = plan_apply(local_units, previous, mode, apply)
    for u in local_units:
        if u.name in plan["unchanged"] or u.name in plan.get("cleared", ()):
            # The host is back at this unit's mode: a pending change to another mode is void.
            st = state.get(u.name) or {}
            stale = (st.get("pending") or {}).get("permissions")
            if stale and stale != mode:
                def clear(doc):
                    pending = dict(doc.get("pending") or {})
                    pending.pop("permissions", None)
                    pending.pop("apply", None)
                    doc["pending"] = pending or None
                state.mutate(u.name, clear)
                if u.name in plan["unchanged"]:
                    plan["unchanged"].remove(u.name)
                    plan.setdefault("cleared", []).append(u.name)
            continue
        if u.name not in plan["will_restart"]:
            continue
        def pending(st):
            st["pending"] = {**(st.get("pending") or {}), "permissions": mode, "apply": plan["apply"]}
        state.mutate(u.name, pending)
        if plan["apply"] == "now":
            units.restart(ctx, u.name)
    return plan


def _unsupported(doc: dict, mode: str) -> str | None:
    """Why `mode` is unsupported by the unit's runtime, or None."""
    from .. import runtimes
    from ..runtimes.base import Unsupported
    runtime = doc.get("runtime")
    if not runtime or runtime not in runtimes.names(include_stub=True):
        return None
    try:
        runtimes.get(runtime).permission_argv(mode, "tui")
    except Unsupported as exc:
        return str(exc)
    except Exception:  # a probe that cannot answer is not a degraded unit
        return None
    return None


def plan_apply(units: list, from_: str, to: str, apply: str | None) -> dict:
    before, after = _mode(from_), _mode(to)
    chosen = apply or ("idle" if PERMISSION_MODES.index(after) < PERMISSION_MODES.index(before) else "next-restart")
    if chosen not in APPLY_MODES:
        raise errors.usage("invalid apply mode", "invalid_value")
    result = {"apply": chosen, "will_restart": [], "unchanged": [], "skipped": [], "cleared": [], "degraded": []}
    for u in units:
        doc = u.to_json() if hasattr(u, "to_json") else u
        name = doc.get("name") or doc.get("id")
        pending = (doc.get("permissions") or {}).get("pending") if isinstance(doc.get("permissions"), dict) else doc.get("pending")
        if doc.get("in_place"):
            result["skipped"].append(name)
        elif before == after or doc.get("permission", before) == after:
            (result["cleared"] if pending and pending != after else result["unchanged"]).append(name)
        else:
            result["will_restart"].append(name)
            reason = _unsupported(doc, after)
            if reason:
                result["degraded"].append({"unit": name, "fallback": "ask", "reason": reason})
    if result["degraded"]:
        result["warning"] = f"{PERMISSION_LABELS[after] if after == 'unattended' else after} is not supported by every unit runtime; the degraded units will run as ask"
    for key in ("cleared", "degraded"):
        if not result[key]:
            del result[key]
    return result


def drift(cfg, host_doc: dict) -> list[str]:
    host = host_doc.get("self") or host_doc.get("id") or host_doc.get("host", {}).get("id")
    desired = notify._conf(cfg, "permissions", {"mode": "ask"}, host=host)
    actual = host_doc.get("permissions") or host_doc.get("host", {}).get("permissions") or {"mode": "ask"}
    return ["permissions"] if desired != actual else []


def cmd_host_permissions(ctx: Ctx, a: argparse.Namespace) -> dict:
    return {"hosts": [{"id": h.id, "mode": h.mode, "label": PERMISSION_LABELS[h.mode],
                       **h.permissions} for h in inventory.hosts(ctx.cfg)]}
