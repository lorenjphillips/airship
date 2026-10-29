"""Per-unit plan snapshots and transparent user statusline chaining."""
from __future__ import annotations

import json
from pathlib import Path

from ... import paths, store, util
from ..usage import _epoch, _number, _text
from .session import _root


def _settings(cwd):
    files = [_root() / "settings.json"]
    directory = Path(cwd).resolve()
    for parent in [*reversed(directory.parents), directory]:
        files.extend([parent / ".claude" / "settings.json", parent / ".claude" / "settings.local.json"])
    files.extend([_root() / "managed-settings.json",
                  Path("/Library/Application Support/ClaudeCode/managed-settings.json"),
                  Path("/etc/claude-code/managed-settings.json")])
    selected = {}
    for path in files:
        try:
            settings = store.read_json(path, {})
            if isinstance(settings, dict) and "statusLine" in settings:
                selected = settings["statusLine"]
        except (OSError, ValueError):
            continue
    if not isinstance(selected, dict) or selected.get("type") != "command" or not isinstance(selected.get("command"), str):
        return {}
    return selected


def _snapshot(payload):
    limits = payload.get("rate_limits")
    if not isinstance(limits, dict):
        return None
    observed_at = util.now()
    windows = []
    for identifier, minutes in (("five_hour", 300), ("seven_day", 10080)):
        native = limits.get(identifier)
        if not isinstance(native, dict):
            continue
        percent = _number(native.get("used_percentage"))
        if percent is not None and percent > 100:
            percent = None
        reset = _epoch(native.get("resets_at"))
        if percent is None and reset is None:
            continue
        windows.append({"id": identifier, "used_percent": percent, "window_minutes": minutes,
                        "resets_at": reset, "observed_at": observed_at})
    if not windows:
        return None
    plan = _text(payload.get("subscription_type")) or _text(payload.get("plan_type"))
    return {"plan": plan, "observed_at": observed_at, "windows": windows}


def _record(runtime, unit, launch_id, payload):
    if not unit or not isinstance(payload, dict):
        return
    snapshot = _snapshot(payload)
    context = payload.get("context_window")
    window = context.get("context_window_size") if isinstance(context, dict) else None
    window = window if type(window) is int and window > 0 else None
    if snapshot is None and window is None:
        return
    path = paths.unit_state(unit)
    with store.locked(store.lock_path(path)):
        current = store.read_json(path, {})
        if not isinstance(current, dict) or current.get("runtime") != runtime or current.get("in_place"):
            return
        if not payload.get("session_id") or payload["session_id"] != current.get("session_id"):
            return
        if not launch_id or launch_id != current.get("launch_id") or current.get("move"):
            return
        fields = {}
        previous = current.get("usage_snapshot")
        if snapshot and not (isinstance(previous, dict) and (previous.get("observed_at") or 0) > snapshot["observed_at"]):
            fields["usage_snapshot"] = snapshot
        if window is not None:
            model = payload.get("model")
            fields["context_snapshot"] = {"session_id": payload["session_id"], "window": window,
                "model": _text(model.get("id")) if isinstance(model, dict) else None, "observed_at": util.now()}
        if fields:
            store.update_json(path, lambda state: {**state, **fields})


def _run(runtime, payload, *, unit, launch_id, command):
    try:
        _record(runtime, unit, launch_id, json.loads(payload))
    except Exception:
        pass
    if not command:
        return util.Proc(0, "", "")
    return util.run(["/bin/sh", "-c", command], input=payload, timeout=None)
