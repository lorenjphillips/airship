"""Initialize a controller or a worker without interactive input."""
from __future__ import annotations

import os
import sys
from pathlib import Path
from typing import TYPE_CHECKING

from .. import config, errors, inventory, paths, store
from ..model import PERMISSION_LABELS, PERMISSION_MODES
from . import _external_files, _probe_python, _record, _wrapper


if TYPE_CHECKING:
    import argparse
    from ..context import Ctx


def _service_plan(enabled):
    if not enabled:
        return [], {"backend": None, "installed": False}, {"hosted_by": "cli", "service": None}
    from ..host import platform, scheduler, server
    kind = scheduler.backend()
    if kind == "launchd":
        labels = [f"{platform.BUNDLE_PREFIX}.{stem}" for stem in ("tick-fast", "tick", "tmux")]
        outside = [str(Path.home() / "Library/LaunchAgents" / (label + ".plist")) for label in labels]
        service = server.TMUX_SERVICE_LABEL
    elif kind == "systemd":
        names = [f"airship-{stem}.{suffix}" for stem in ("tick-fast", "tick") for suffix in ("service", "timer")]
        names.append("airship-tmux.service")
        outside = [str(Path.home() / ".config/systemd/user" / name) for name in names]
        service = "airship-tmux"
    else:
        outside, service = ["crontab"], None
    return outside, {"backend": kind, "installed": True}, {"hosted_by": kind if service else "cli", "service": service}


def init(ctx, framework: str = "default", permissions: str = "ask", confirm: str | None = None, *, scheduler: bool = True, host_mode: bool = False) -> dict:
    if permissions not in PERMISSION_MODES:
        raise errors.usage("invalid permission mode", "invalid_value")
    cfg = ctx.cfg
    if host_mode and not paths.host_file().exists():
        raise errors.usage("worker initialization requires a pushed host.json", "config_invalid")
    hid = cfg.self_id
    previous = inventory.get(cfg, hid).mode
    if host_mode and (permissions != previous or framework != config.resolved(cfg)["framework"]):
        config._controller(cfg)
        raise errors.usage("worker initialization must preserve pushed settings", "invalid_value")
    if PERMISSION_MODES.index(permissions) > PERMISSION_MODES.index(previous):
        if confirm != f"{permissions} {hid}":
            raise errors.confirmation_required("loosening permissions requires confirmation", f"{permissions} {hid}")
        if ctx.caller.managed:
            raise errors.refused("units cannot change permissions", "operator_only")
    if not host_mode:
        config._controller(cfg)
        from .hosts import _ensure_controller_name
        _ensure_controller_name(ctx)
        cfg = ctx.cfg
        hid = cfg.self_id
    if ctx.dry_run:
        outside, sched, service = _service_plan(scheduler)
        return {"home": str(paths.home()), "framework": framework, "permissions": {"mode": permissions, "label": PERMISSION_LABELS[permissions]},
                "files_outside_home": outside, "scheduler": sched, "server": service}
    if scheduler:
        from ..host import scheduler as schedule
        schedule._require_service_access()
    paths.ensure_layout()
    if not paths.bin_wrapper().is_file() or not paths.zipapp().is_file():
        from .hosts import _archive
        python = _probe_python(sys.executable)
        if not python:
            raise errors.refused("Python 3.12 or newer is required", "requirement_missing")
        store.write_bytes(paths.zipapp(), _archive(), mode=0o755)
        store.write_text(paths.bin_wrapper(), _wrapper(python, paths.zipapp()), mode=0o755)
    from ..framework import loader
    loader.extract_builtins()
    if not host_mode and framework not in loader.m.RESERVED_NAMES:
        loader._resolve(framework, cfg)
    if not host_mode and not paths.config_file().exists():
        cfg.raw.update(self=hid, framework=framework)
        cfg.raw.setdefault("hosts", {}).setdefault(hid, {})
        cfg.raw["hosts"][hid]["permissions"] = {"mode": permissions}
        config.save(cfg)
    elif not host_mode and permissions != previous:
        from ..core import permissions as modes
        modes.change(ctx, hid, permissions, confirm, None)
    if not host_mode and config.resolved(cfg)["framework"] != framework:
        config.set_(cfg, "framework", framework)
        config.save(cfg)
    if not host_mode:
        config._apply(inventory.host_doc(cfg, hid))
    from .terminfo import _install
    _install()
    sched = {"backend": None, "installed": False}
    service = {"hosted_by": "cli", "service": None}
    def remember(data):
        data.setdefault("version", 1)
        data["scheduler"] = bool(scheduler)
    store.update_json(paths.install_file(), remember)
    if scheduler:
        from ..host import scheduler as schedule, server
        tick = config.resolved(cfg)["tick"]
        written = schedule.install({tick["fast_seconds"]: [*paths.self_argv(), "tick", "--fast"],
                                    tick["every_minutes"] * 60: [*paths.self_argv(), "tick"]})
        for name in written:
            if (name.startswith("/") or name.startswith("~")) and name not in _external_files():
                _record(schedule.backend(), name)
        sched = schedule.status()
        owner = schedule.backend()
        service = server.rehost(owner if owner in ("launchd", "systemd") else "cli")
        for key in ("path", "service_path"):
            if service.get(key):
                _record(owner, service[key])
    def mark(data):
        data.update(version=1, host=hid, initialized=True)
        data.setdefault("outside", [])
    store.update_json(paths.install_file(), mark)
    if not cfg.raw.get("models"):
        # The CLI owns rendering; this is also useful to machine callers.
        message = "no default models set: claude and codex will use their own defaults (airship models use …)"
    else:
        message = None
    return {"home": str(paths.home()), "framework": config.resolved(cfg)["framework"],
            "permissions": {"mode": inventory.get(cfg, hid).mode, "label": PERMISSION_LABELS[inventory.get(cfg, hid).mode]},
            "files_outside_home": _external_files(), "scheduler": sched, "server": service, "message": message}


def cmd_init(ctx: Ctx, a: argparse.Namespace) -> dict:
    provided = getattr(a, "provided", {"--framework", "--permissions"})
    framework = a.framework if "--framework" in provided else config.resolved(ctx.cfg)["framework"]
    mode = "unattended" if a.unattended else a.permissions if "--permissions" in provided else inventory.get(ctx.cfg, ctx.host_id).mode
    if a.no_scheduler and getattr(a, "scheduler", False):
        raise errors.usage("--scheduler and --no-scheduler exclude each other", "bad_args")
    # An earlier `init --no-scheduler` is a choice: a bare rerun keeps it until --scheduler says otherwise.
    remembered = store.read_json(paths.install_file(), {}).get("scheduler")
    scheduler = not a.no_scheduler and (remembered is not False or getattr(a, "scheduler", False))
    return init(ctx, framework, mode, a.confirm, scheduler=scheduler, host_mode=a.host_mode)
