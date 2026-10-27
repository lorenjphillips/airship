"""Notification events: dedupe → events.jsonl → desktop → notify.command (tmux-and-decisions.md §5).

Also the small config/host helpers the other inbox modules share (`_conf`, `_load_cfg`,
`_self_id`); they live here because this module imports nothing else from core.
"""

from __future__ import annotations

import hashlib
import json
import sys
from pathlib import Path
from typing import Any

from .. import paths, store, util


LEVELS = ("quiet", "normal", "urgent")
EVENTS_KEEP = 2000
EVENTS_MAX_AGE_S = 7 * 86400
NOTIFIED_MAX_AGE_S = 7 * 86400
APP_SEEN_FRESH_S = 60
APP_BUNDLE_ID = "party.airship.app"
COMMAND_TIMEOUT_S = 10

# type -> default level (tmux-and-decisions.md §5.1).
TYPE_LEVEL = {
    "decision": "normal", "blocked": "urgent", "exited": "normal", "restarted": "quiet",
    "restart_giveup": "urgent", "refreshed": "quiet", "refresh_giveup": "normal",
    "stop_failure": "normal", "move": "normal", "framework": "normal",
    "framework_error": "normal", "permission_changed": "normal",
}
# type -> dedupe key prefix where it differs from the type name.
KEY_PREFIX = {"restart_giveup": "giveup", "stop_failure": "stopfail", "framework": "fw",
              "framework_error": "fwerr", "permission_changed": "perm", "refreshed": "refresh",
              "refresh_giveup": "refresh"}
MOVE_LEVEL = {"frozen": "urgent", "moved": "quiet"}

_COMMAND_RUNNER = r"""
import json, subprocess, sys
event, argv = sys.argv[1], sys.argv[2:]
try:
    p = subprocess.run(argv, input=event, text=True, timeout=%d, capture_output=True)
    if p.returncode:
        sys.stderr.write("notify.command exited %%d: %%s\n" %% (p.returncode, p.stderr[-400:]))
except Exception as e:
    sys.stderr.write("notify.command failed: %%s\n" %% e)
""" % COMMAND_TIMEOUT_S


# ---------------------------------------------------------------------------------------------
# Shared helpers (config access that never raises)


def _load_cfg() -> Any:
    """The effective config, or the implicit single-host config when it can't be loaded."""
    from .. import config
    try:
        return config.load()
    except Exception:  # degrade: a notification or hook never fails on a config problem
        return config.Config()


def _raw(cfg: Any) -> dict:
    raw = getattr(cfg, "raw", cfg)
    return raw if isinstance(raw, dict) else {}


def _dig(d: Any, key: str) -> Any:
    cur = d
    for part in key.split("."):
        if not isinstance(cur, dict) or part not in cur:
            return None
        cur = cur[part]
    return cur


def _conf(cfg: Any, key: str, default: Any = None, *, host: str | None = None) -> Any:
    """A dotted config value: the `hosts.<host>` overlay first, then the global key, else default."""
    raw = _raw(cfg)
    if host:
        v = _dig(raw, f"hosts.{host}.{key}")
        if v is not None:
            return v
    v = _dig(raw, key)
    return default if v is None else v


def _self_id(cfg: Any = None) -> str:
    from .. import inventory
    try:
        return inventory.self_id(cfg)
    except Exception:
        return getattr(cfg, "self_id", None) or "local"


# ---------------------------------------------------------------------------------------------
# Events


def _notified_file():
    return paths.state_dir() / "notified.json"


def _key(kind: str, unit: str | None, fingerprint: str | None) -> str:
    parts = [KEY_PREFIX.get(kind, kind)] + [p for p in (unit, fingerprint) if p]
    return ":".join(str(p) for p in parts)


def _level(kind: str, fingerprint: str | None, quiet: bool) -> str:
    if quiet:
        return "quiet"
    if kind == "move" and fingerprint:
        return MOVE_LEVEL.get(fingerprint.rsplit(":", 1)[-1], "normal")
    return TYPE_LEVEL.get(kind, "normal")


def _emit(kind: str, title: str, body: str, *, unit: str | None = None, host: str | None = None,
          fingerprint: str | None = None, quiet: bool = False, key: str | None = None,
          level: str | None = None, data: dict | None = None, cfg: Any = None) -> dict | None:
    """`emit` with an explicit key, level and data. None when the key already fired."""
    cfg = cfg if cfg is not None else _load_cfg()
    key = key or _key(kind, unit, fingerprint)
    level = level or _level(kind, fingerprint, quiet)
    now = util.now()
    ev = util._record_notification({"ts": now, "host": host or _self_id(cfg), "type": kind,
        "level": level, "unit": unit, "title": util.one_line(title, 200),
        "body": util.one_line(body, 400), "key": key,
        "data": {**dict(data or {}), **({"fingerprint": fingerprint} if fingerprint else {})}})
    if ev:
        _deliver_event(cfg, ev)
    return ev


def _deliver_event(cfg, ev):
    if ev["level"] != "quiet":
        for channel in (_desktop, _command):
            try:
                channel(cfg, ev)
            except Exception as e:
                util.log(f"notify channel failed: {e}")


def emit(kind: str, title: str, body: str, *, unit: str | None = None, host: str | None = None, fingerprint: str | None = None, quiet: bool = False) -> dict | None:
    """Emit one event; None when deduplicated."""
    return _emit(kind, title, body, unit=unit, host=host, fingerprint=fingerprint, quiet=quiet)


def _clear(prefix: str, *, keep: str | None = None) -> list[str]:
    """Drop dedupe keys starting with `prefix` (except `keep`): the condition cleared, so the
    same condition showing up again notifies again. Returns the dropped keys."""
    dropped: list[str] = []

    def fn(doc):
        keys = doc.setdefault("keys", {})
        for k in list(keys):
            if k.startswith(prefix) and k != keep:
                dropped.append(k)
                del keys[k]
    if _notified_file().exists():
        store.update_json(_notified_file(), fn, default={})
    return dropped


def _fingerprint(kind: str, text: str, options: list[str] | tuple[str, ...] = ()) -> str:
    """`sha1(kind \\0 text \\0 options…)` (runtimes.md §6.3)."""
    raw = kind + "\0" + text + "\0" + "\0".join(options)
    return hashlib.sha1(raw.encode("utf-8")).hexdigest()


def _recent(limit: int = 50, after: int | None = None) -> list[dict]:
    """The newest events (at most `limit`), optionally only those with `seq > after`."""
    evs = store.read_jsonl(paths.events_file(), limit=max(limit * 4, limit))
    if after is not None:
        evs = [e for e in evs if int(e.get("seq") or 0) > after]
    return evs[-limit:] if limit else []


def _prune() -> dict:
    """Full-tick retention: events.jsonl to the last 2000 lines or 7 days (whichever is fewer);
    dedupe keys older than 7 days."""
    now = util.now()
    with store.locked(store.lock_path(_notified_file())), store.locked(store.lock_path(paths.events_file())):
        evs = store.read_jsonl(paths.events_file())
        kept = [e for e in evs if now - int(e.get("ts") or 0) <= EVENTS_MAX_AGE_S][-EVENTS_KEEP:]
        if len(kept) != len(evs):
            text = "".join(json.dumps(e, ensure_ascii=False, separators=(",", ":")) + "\n"
                           for e in kept)
            store.write_text(paths.events_file(), text)
        doc = store.read_json(_notified_file(), {}) or {}
        keys = doc.get("keys") or {}
        stale = [k for k, ts in keys.items() if now - int(ts or 0) > NOTIFIED_MAX_AGE_S]
        for k in stale:
            del keys[k]
        if stale:
            store.write_json(_notified_file(), doc)
    return {"events_dropped": len(evs) - len(kept), "keys_dropped": len(stale)}


def _app_seen(ts: int | None = None) -> None:
    """Record that an app client read this host's status (suppresses `desktop: auto`)."""
    store.update_json(paths.state_dir() / "app_seen.json", lambda _: {"ts": util.now() if ts is None else ts})


def _app_recent() -> bool:
    seen = store.read_json(paths.state_dir() / "app_seen.json", {}) or {}
    return bool(seen) and 0 <= util.now() - int(seen.get("ts") or 0) <= APP_SEEN_FRESH_S


# ---------------------------------------------------------------------------------------------
# Channels


def _installed_app() -> Path | None:
    """The macOS app bundle installed for this user, which posts notifications under its own name."""
    for root in (Path.home() / "Applications", Path("/Applications")):
        if (root / "Airship.app").is_dir():
            return root / "Airship.app"
    return None


def _desktop(cfg: Any, ev: dict) -> bool:
    mode = _conf(cfg, "notify.desktop", "auto")
    if mode is False or mode == "false":
        return False
    if mode not in (True, "true") and _app_recent():
        return False
    title, body = ev["title"], ev["body"]
    if sys.platform == "darwin":
        if util.run(["launchctl", "managername"], timeout=5).out.strip() != "Aqua":
            return False
        # With the app installed, start it hidden: it reads the event from status and posts it
        # itself, so the popup carries Airship's name and opens the unit when clicked.
        if _installed_app() is not None and util.run(["open", "-g", "-j", "-b", APP_BUNDLE_ID], timeout=10).ok:
            return True
        script = f"display notification {json.dumps(body)} with title {json.dumps(title)}"
        return util.run(["osascript", "-e", script], timeout=10).ok
    if sys.platform.startswith("linux"):
        # notify-send fails quietly without a display session, which is the check we need.
        return util.run(["notify-send", title, body], timeout=10).ok
    return False


def _command(cfg: Any, ev: dict) -> bool:
    argv = _conf(cfg, "notify.command")
    if not argv:
        return False
    if isinstance(argv, str):
        argv = [argv]
    threshold = _conf(cfg, "notify.command_level", "normal")
    if LEVELS.index(ev["level"]) < LEVELS.index(threshold if threshold in LEVELS else "normal"):
        return False
    util.spawn_detached([sys.executable, "-c", _COMMAND_RUNNER, json.dumps(ev), *map(str, argv)],
                        paths.log_file("airship.log"))
    return True
