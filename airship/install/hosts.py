"""Inventory edits, remote bootstrap and host diagnostics."""
from __future__ import annotations

import copy
import hashlib
import json
import os
import re
import shlex
import socket
import subprocess
import sys
import tempfile
import uuid
from pathlib import Path
from typing import TYPE_CHECKING

from .. import VERSION, config, errors, inventory, paths, store, transport
from ..model import HOST_ID_RE, PERMISSION_LABELS, PERMISSION_MODES
from . import _probe_python, _wrapper


if TYPE_CHECKING:
    import argparse
    from ..context import Ctx

_OPTIONS = ("label", "slots", "heavy_slots", "min_free_pct", "min_disk_gb", "tags", "accepts", "evacuate_target", "extra_path")


def _ensure_controller_name(ctx):
    """Persist a real controller identity before initialization or inventory expansion."""
    config._controller(ctx.cfg)
    if ctx.cfg.self_id != "local":
        return
    def rename(cfg):
        if cfg.self_id != "local":
            return
        base = re.sub(r"[^a-z0-9-]+", "-", socket.gethostname().split(".")[0].lower()).strip("-")[:32]
        if not base or base in ("local", "localhost", "all", "auto"):
            base = "host-" + uuid.uuid4().hex[:12]
        hid, suffix = base, 2
        while hid in cfg.raw.get("hosts", {}):
            hid = base[:27] + f"-{suffix}"
            suffix += 1
        cfg.raw.setdefault("hosts", {})[hid] = cfg.raw["hosts"].pop("local", {})
        cfg.raw["self"] = hid
    if ctx.dry_run or not paths.config_file().exists():
        cfg = copy.deepcopy(ctx.cfg)
        rename(cfg)
    else:
        # Match tick -> config/state lock ordering. Running units are never restarted.
        with store.locked(paths.state_dir() / "tick.lock"), store.locked(store.lock_path(paths.config_file())):
            cfg = config.load()
            from .uninstall import _moves
            active = _moves()
            if active:
                raise errors.AirshipError("in_progress", "moves must finish before renaming the controller",
                    code="move_in_progress", details={"moves": active},
                    hint="airship move resume <id> or airship move rollback <id>")
            rename(cfg)
            config.save(cfg)
            from ..core import state
            for name in state.names():
                state.mutate(name, lambda st: st.update(host=cfg.self_id) if st.get("host") == "local" else None)
            for path in paths.history_dir().glob("*.json"):
                store.update_json(path, lambda d: d.update(host=cfg.self_id) if d.get("host") == "local" else None)
            with store.locked(paths.decisions_dir() / ".lock"):
                for path in paths.decisions_dir().glob("*.json"):
                    def update_decision(doc):
                        if doc.get("host") == "local":
                            doc["host"] = cfg.self_id
                        if doc.get("asker", {}).get("host") == "local":
                            doc["asker"]["host"] = cfg.self_id
                        if doc.get("asker", {}).get("caller_host") == "local":
                            doc["asker"]["caller_host"] = cfg.self_id
                    store.update_json(path, update_decision)
            from ..host import tmux
            server = tmux.managed(cfg)
            for pane in server.panes():
                if pane.unit and pane.tags.get("host") == "local":
                    server.set_tags(pane.pane_id, {"host": cfg.self_id})
            def bookkeeping(doc):
                if "local" in doc:
                    doc[cfg.self_id] = doc.pop("local")
            store.update_json(paths.state_dir() / "hosts.json", bookkeeping)
            config._apply(inventory.host_doc(cfg, cfg.self_id))
    ctx.set("cfg", cfg)
    ctx.set("host_id", cfg.self_id)
    ctx.set("host", inventory.get(cfg, cfg.self_id))
    if ctx.has("caller") and ctx.caller.host == "local":
        ctx.caller.host = cfg.self_id


def _options(opts):
    clean = {k: v for k, v in opts.items() if k in _OPTIONS and v is not None}
    for key in ("tags", "accepts", "extra_path"):
        if isinstance(clean.get(key), str):
            clean[key] = [v.strip() for v in clean[key].split(",") if v.strip()]
    if isinstance(clean.get("evacuate_target"), str):
        clean["evacuate_target"] = clean["evacuate_target"] == "on"
    return clean


def _save_edit(ctx, change):
    config._controller(ctx.cfg)
    if ctx.dry_run:
        cfg = copy.deepcopy(ctx.cfg)
        change(cfg)
        issues = config.validate(cfg.raw)
        if issues:
            raise errors.usage("; ".join(issues), "invalid_value")
        return cfg
    with store.locked(store.lock_path(paths.config_file())):
        cfg = config.load() if paths.config_file().exists() else copy.deepcopy(ctx.cfg)
        change(cfg)
        issues = config.validate(cfg.raw)
        if issues:
            raise errors.usage("; ".join(issues), "invalid_value")
        if not ctx.dry_run:
            config.save(cfg)
            ctx.set("cfg", cfg)
    return cfg


def _confirm(ctx, hid, mode, confirm, old="ask"):
    if mode not in PERMISSION_MODES:
        raise errors.usage("invalid permissions mode", "invalid_value")
    if mode != old:
        if ctx.caller.managed:
            raise errors.refused("units cannot change permissions", "operator_only")
    if not ctx.dry_run and PERMISSION_MODES.index(mode) > PERMISSION_MODES.index(old) and confirm != f"{mode} {hid}":
        raise errors.confirmation_required("loosening permissions requires confirmation", f"{mode} {hid}",
            details={"from": old, "to": mode,
                     "explanation": "New sessions run every command without asking and without a sandbox." if mode == "unattended" else "The runtime reviewer approves routine actions and asks about risky ones.",
                     "undo": f"airship host set {hid} --permissions {old}"})


def add(ctx, host_id: str, ssh: str, opts: dict, *, deploy: bool = True) -> dict:
    from ..core import policy
    policy.require_operator(ctx, True)
    config._controller(ctx.cfg)
    if not HOST_ID_RE.fullmatch(host_id) or host_id in ("all", "auto", "local"):
        raise errors.usage("invalid host id", "invalid_name")
    mode = opts.get("permissions") or "ask"
    _confirm(ctx, host_id, mode, opts.get("confirm"))
    _ensure_controller_name(ctx)
    entry = {"ssh": ssh, **_options(opts), "permissions": {"mode": mode}}
    def change(cfg):
        if host_id in cfg.raw.get("hosts", {}):
            raise errors.refused("host already exists", "already_exists")
        cfg.raw.setdefault("hosts", {cfg.self_id: {}})[host_id] = entry
    cfg = _save_edit(ctx, change)
    if ctx.dry_run:
        return {"host": inventory.get(cfg, host_id).to_json(), "deployed": False, "check": {"verdict": "ok", "checks": []}}
    if deploy:
        # Keep the public argument name while calling the module function.
        result = globals()["deploy"](ctx, host_id)
        report = check(ctx, host_id)["hosts"][host_id]
    else:
        result = {"ok": False}
        report = {"verdict": "ok", "checks": []}
    return {"host": inventory.get(ctx.cfg, host_id).to_json(), "deployed": bool(result.get("ok")), "check": report}


def ls(ctx) -> list[dict]:
    return [{"id": h.id, "label": h.display, "ssh": h.ssh, "local": h.id == ctx.cfg.self_id,
             "slots": h.slots, "heavy_slots": h.heavy_slots, "accepts": h.accepts,
             "tags": h.tags, "permissions": {"mode": h.mode, "label": PERMISSION_LABELS[h.mode]},
             "evacuate_target": h.evacuate_target} for h in inventory.hosts(ctx.cfg)]


def _live_rows(result):
    if not result.ok:
        raise errors.AirshipError.from_json(result.error)
    data = result.data or {}
    rows = data.get("units", [])
    if not rows and data.get("hosts"):
        rows = [u for h in data["hosts"] for u in h.get("units", [])]
    return [r for r in rows if r.get("activity") not in ("stopped", "done", "failed")]


def show(ctx, host_id: str) -> dict:
    h = inventory.get(ctx.cfg, host_id)
    local = h.id == ctx.cfg.self_id
    result = transport.call(ctx.cfg, h.id, ["status", "--brief"])
    rows = []
    if result.ok:
        if local:
            from ..core import units
            rows = [u.id for u in units.list_units()]
        else:
            snapshot = transport.call(ctx.cfg, h.id, ["ls"])
            rows = [u.get("id", u.get("name")) for u in _live_rows(snapshot)] if snapshot.ok else []
    policy = {**h.permissions, "mode": h.mode, "label": PERMISSION_LABELS[h.mode]}
    live_permissions = next((row.get("permissions", {}) for row in (result.data or {}).get("hosts", [])
                             if row.get("id") == h.id), {}) if result.ok else {}
    policy["flags"] = live_permissions.get("flags", {})
    if local and not policy["flags"]:
        from .. import runtimes
        from ..runtimes.base import Unsupported
        for name in runtimes.names():
            policy["flags"][name] = {}
            for mode in PERMISSION_MODES:
                try:
                    policy["flags"][name][mode] = runtimes.get(name).permission_argv(mode, "tui")
                except Unsupported:
                    policy["flags"][name][mode] = runtimes.get(name).permission_argv("ask", "tui")
    return {"host": h.to_json(), "permissions": policy, "affected_units": rows,
            "audit_tail": store.read_jsonl(paths.audit_file(), limit=20) if local else [],
            "version": VERSION if local else next((row.get("version") for row in (result.data or {}).get("hosts", []) if row.get("id") == h.id), None), "reachable": result.ok}


def check(ctx, host_id: str | None = None, *, all_hosts: bool = False) -> dict:
    ids = inventory._routable_ids(ctx.cfg) if all_hosts else [inventory.get(ctx.cfg, host_id or ctx.cfg.self_id).id]
    reports = {}
    for hid in ids:
        if hid == ctx.cfg.self_id:
            from .doctor import doctor
            reports[hid] = doctor(ctx).to_json()
        else:
            result = transport.call(ctx.cfg, hid, ["doctor"])
            if (not result.ok and (result.error or {}).get("code") == "requirement_missing"
                    and isinstance(result.data, dict) and isinstance(result.data.get("checks"), list)):
                reports[hid] = result.data
            elif not result.ok:
                if not all_hosts:
                    raise errors.AirshipError.from_json(result.error, data=result.data)
                error = result.error or {}
                unreachable = error.get("kind") == "unreachable"
                reports[hid] = {"verdict": "fail", "checks": [{"id": "ssh" if unreachable else "doctor", "area": "host", "level": "fail",
                    "title": f"{hid} is unreachable" if unreachable else f"{hid}: {error.get('message', 'doctor could not run')}",
                    "detail": error.get("message", ""), "remedy": error.get("hint")}], "error": error}
            else:
                reports[hid] = result.data
    return {"hosts": reports}


def _bootstrap(cfg, hid, command, payload=b""):
    argv = transport.ssh_argv(cfg, hid, [])
    argv[-1] = command
    try:
        proc = subprocess.run(argv, input=payload, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=120)
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise errors.unreachable(f"bootstrap failed: {exc}") from exc
    if proc.returncode:
        raise errors.unreachable("host bootstrap failed", details={"stderr": proc.stderr.decode(errors="replace")[:1000]})
    return proc.stdout


def _archive():
    archive = paths.running_zipapp()
    if archive is not None:
        return archive.read_bytes()
    # Source invocations must deploy the code they are running, not an older install.
    builder = Path(__file__).resolve().parents[2] / "packaging" / "build_zipapp.py"
    if not builder.is_file():
        raise errors.refused("no zipapp is available to deploy", "requirement_missing", hint="build airship.pyz first")
    with tempfile.TemporaryDirectory(prefix="airship-build-") as tmp:
        dest = Path(tmp) / "airship.pyz"
        proc = subprocess.run([sys.executable, str(builder), "--out", str(dest)], stdin=subprocess.DEVNULL,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=60)
        if proc.returncode:
            raise errors.internal("zipapp build failed", details={"stderr": proc.stderr.decode(errors="replace")})
        return dest.read_bytes()


def deploy(ctx, host_id: str) -> dict:
    from ..core import policy
    policy.require_operator(ctx, True)
    config._controller(ctx.cfg)
    h = inventory.get(ctx.cfg, host_id)
    if ctx.dry_run:
        return {"ok": True, "version": VERSION, "python": h.python, "framework_digest": None}
    data = _archive()
    if h.id == ctx.cfg.self_id:
        python = _probe_python(sys.executable)
        if not python:
            raise errors.refused("Python 3.12 or newer is required", "requirement_missing")
        paths.ensure_layout()
        store.write_bytes(paths.zipapp(), data, mode=0o755)
        store.write_text(paths.bin_wrapper(), _wrapper(python, paths.zipapp()), mode=0o755)
    else:
        # Probe interpreters rather than trusting names or --version output. Skip the macOS developer-tools stub.
        probe = 'import json,sys; assert sys.version_info >= (3,12); print(json.dumps(sys.executable))'
        candidates = ["python3.14", "python3.13", "python3.12", "python3", "/opt/homebrew/bin/python3", "/usr/local/bin/python3", "/usr/bin/python3"]
        script = 'PATH="$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"; export PATH; '
        script += 'for p in ' + " ".join(map(shlex.quote, candidates)) + '; do '
        script += 'if [ "$p" = /usr/bin/python3 ] && [ "$(uname -s)" = Darwin ] && ! xcode-select -p >/dev/null 2>&1; then continue; fi; '
        script += '"$p" -c ' + shlex.quote(probe) + ' 2>/dev/null && exit 0; done; exit 1'
        try:
            python = json.loads(_bootstrap(ctx.cfg, h.id, script))
        except ValueError as exc:
            raise errors.unreachable("remote Python probe returned invalid output") from exc
        if not isinstance(python, str) or not os.path.isabs(python):
            raise errors.unreachable("remote Python did not report an absolute executable")
        digest = hashlib.sha256(data).hexdigest()
        setup = '''import hashlib,os,pathlib,shlex,sys,tempfile
root=pathlib.Path.home()/'.airship'
root.mkdir(mode=0o700,exist_ok=True)
os.chmod(root,0o700)
for part in ('bin','lib'): (root/part).mkdir(exist_ok=True)
data=sys.stdin.buffer.read()
assert hashlib.sha256(data).hexdigest()==sys.argv[1], 'checksum mismatch'
for path,content in ((root/'lib/airship.pyz',data),(root/'bin/airship',('#!/bin/sh\\nexec '+shlex.quote(sys.executable)+' '+shlex.quote(str(root/'lib/airship.pyz'))+' "$@"\\n').encode())):
 fd,tmp=tempfile.mkstemp(dir=path.parent)
 with os.fdopen(fd,'wb') as f: f.write(content); f.flush(); os.fsync(f.fileno())
 os.chmod(tmp,0o755); os.replace(tmp,path)
 descriptor=os.open(path.parent,os.O_RDONLY)
 try: os.fsync(descriptor)
 finally: os.close(descriptor)
'''
        _bootstrap(ctx.cfg, h.id, shlex.join([python, "-c", setup, digest]), data)
    _save_edit(ctx, lambda cfg: cfg.raw.setdefault("hosts", {}).setdefault(h.id, {}).__setitem__("python", python))
    config._partial(config._push(ctx.cfg, [h.id]))
    from ..framework import loader
    try:
        framework = loader.sync(ctx.cfg, h.id)
    except errors.AirshipError as exc:
        if exc.code not in ("framework_missing", "framework_invalid", "framework_incompatible"):
            raise
        ctx.warn(exc.code, exc.message, exc.hint)
        framework = {}
    if h.id == ctx.cfg.self_id:
        from .init import init
        init(ctx, framework=config.resolved(ctx.cfg)["framework"], permissions=inventory.get(ctx.cfg, h.id).mode,
             scheduler=not config._test_services_disabled() and store.read_json(paths.install_file(), {}).get("scheduler") is not False)
    else:
        argv = ["init", "--host-mode"]
        if config._test_services_disabled():
            argv.append("--no-scheduler")
        result = transport.call(ctx.cfg, h.id, argv)
        if not result.ok:
            raise errors.AirshipError.from_json(result.error)
    return {"ok": True, "version": VERSION, "python": python, "framework_digest": framework.get("digest")}


def set_(ctx, host_id: str, opts: dict) -> dict:
    config._controller(ctx.cfg)
    host = inventory.get(ctx.cfg, host_id)
    mode = opts.get("permissions")
    if opts.get("unattended"):
        mode = "unattended" if opts["unattended"] == "on" else "ask"
    if mode:
        _confirm(ctx, host.id, mode, opts.get("confirm"), host.mode)
    clean = _options(opts)
    def change(cfg):
        cfg.raw.setdefault("hosts", {}).setdefault(host.id, {}).update(clean)
    cfg = _save_edit(ctx, change)
    if ctx.dry_run:
        if mode:
            from ..core import permissions
            return {**permissions.change(ctx, host.id, mode, opts.get("confirm"), opts.get("apply")),
                    "host_config": inventory.get(cfg, host.id).to_json(), "dry_run": True}
        return {"host": inventory.get(cfg, host.id).to_json(), "pushed": [], "stale": []}
    changed = {}
    if mode and mode != host.mode:
        from ..core import permissions
        pending = False
        try:
            changed = permissions.change(ctx, host.id, mode, opts.get("confirm"), opts.get("apply"))
        except errors.AirshipError as exc:
            if exc.kind != "partial":
                raise
            changed, pending = exc.data or {}, True
        ctx.set("cfg", config.load())
        others = [h.id for h in inventory.hosts(ctx.cfg) if h.id != host.id]
        pushed = config._push(ctx.cfg, others)
        pushed["stale" if pending else "pushed"].append(host.id)
        return config._partial({**changed, "host": host.id, **pushed})
    return config._partial({"host": inventory.get(ctx.cfg, host.id).to_json(), **config._push(ctx.cfg)})


def rm(ctx, host_id: str, *, force: bool = False, uninstall: bool = False) -> dict:
    config._controller(ctx.cfg)
    h = inventory.get(ctx.cfg, host_id)
    if h.id == ctx.cfg.self_id:
        raise errors.refused("the controller cannot remove itself", "single_host")
    if not force:
        live = _live_rows(transport.call(ctx.cfg, h.id, ["ls"]))
        if live:
            raise errors.refused("host has live units", "host_has_units", details={"units": live})
    if ctx.dry_run:
        return {"removed": h.id}
    if uninstall:
        result = transport.call(ctx.cfg, h.id, ["uninstall"])
        if not result.ok:
            raise errors.AirshipError.from_json(result.error)
    _save_edit(ctx, lambda cfg: cfg.raw["hosts"].pop(h.id))
    result = config._push(ctx.cfg)
    store.update_json(paths.state_dir() / "hosts.json", lambda data: (data.pop(h.id, None), data)[1])
    return config._partial({"removed": h.id, **result})


def cmd_host_add(ctx: Ctx, a: argparse.Namespace) -> dict:
    return add(ctx, a.id, a.ssh, vars(a), deploy=not a.no_deploy)


def cmd_host_ls(ctx: Ctx, a: argparse.Namespace) -> dict:
    return {"hosts": ls(ctx)}


def cmd_host_show(ctx: Ctx, a: argparse.Namespace) -> dict:
    return show(ctx, a.id)


def cmd_host_check(ctx: Ctx, a: argparse.Namespace) -> dict:
    if getattr(a, "ssh", None):
        if a.id or a.all_hosts:
            raise errors.usage("--ssh cannot be combined with an id or --all")
        from .host_setup import preflight
        return {"hosts": {a.ssh: preflight(ctx, a.ssh)}}
    return check(ctx, a.id, all_hosts=a.all_hosts)


def cmd_host_deploy(ctx: Ctx, a: argparse.Namespace) -> dict:
    from ..core import policy
    policy.require_operator(ctx, True)
    _ensure_controller_name(ctx)
    ids = [h.id for h in inventory.hosts(ctx.cfg)] if a.id == "all" else [inventory.get(ctx.cfg, a.id).id]
    results = {}
    for hid in ids:
        try:
            results[hid] = deploy(ctx, hid)
        except errors.AirshipError as exc:
            if a.id != "all":
                raise
            results[hid] = {"ok": False, "error": exc.to_json()}
    if any(not row.get("ok") for row in results.values()):
        raise errors.AirshipError("partial", "some hosts could not be deployed", data={"hosts": results})
    return {"hosts": results}


def cmd_host_set(ctx: Ctx, a: argparse.Namespace) -> dict:
    return set_(ctx, a.id, vars(a))


def cmd_host_rm(ctx: Ctx, a: argparse.Namespace) -> dict:
    return rm(ctx, a.id, force=a.force, uninstall=a.uninstall)
