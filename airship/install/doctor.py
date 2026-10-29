"""Health checks that stay useful even when configuration is broken."""
from __future__ import annotations

import os
import shutil
import shlex
import subprocess
import sys
from pathlib import Path
from typing import TYPE_CHECKING

from .. import VERSION, config, errors, inventory, paths, runtimes, store, transport
from ..model import Check, PERMISSION_LABELS, Report
from . import _digest, _matches_digest, _probe_python

if TYPE_CHECKING:
    import argparse
    from ..context import Ctx



def _row(id, level, title, detail="", remedy=None):
    # A passing check needs no remedy; details are plain strings, never Python reprs.
    return Check(id=id, level=level, title=title, area=id.split(".")[0], detail=str(detail or ""),
                 remedy=None if level == "pass" else remedy)


def _slug(text):
    return "".join(ch if ch.isalnum() else "-" for ch in text.lower()).strip("-")


def _power_rows(facts):
    if not facts:
        return []
    rows = []
    warning = "info" if facts["battery"] else "warn"
    if facts["battery"] is None:
        rows.append(_row("power.battery", "info", "Battery status could not be read"))
    settings = facts["settings"]
    if settings is None:
        rows.append(_row("power.settings", "info", "Power settings could not be read"))
    else:
        for key, expected, title, negative, level in (
                ("sleep", 0, "Never sleeps", "Sleeps when idle", warning),
                ("autorestart", 1, "Restarts after power loss", "Doesn't restart after power loss", warning),
                ("womp", 1, "Wakes for network access", "Doesn't wake for network access", "info")):
            value = settings.get(key)
            if value is None:
                rows.append(_row(f"power.{key}", "info", f"{key} setting could not be read", "Setting could not be read"))
            else:
                rows.append(_row(f"power.{key}", "pass" if value == expected else level, title if value == expected else negative,
                                 f"{key}: {value if value is not None else 'not reported'}",
                                 f"sudo pmset -a {key} {expected}"))
    vault = facts["filevault"]
    rows.append(_row("power.filevault", "info" if vault is None else warning if vault else "pass",
                     "FileVault unlock needed after restart" if vault else "FileVault permits unattended restart" if vault is False else "FileVault status could not be read",
                     "After a power loss, the Mac waits at the FileVault unlock screen and airship can't restart work" if vault else "",
                     "unlock it after each restart (for example over Screen Sharing), or turn FileVault off with sudo fdesetup disable if you accept the risk" if vault else None))
    if "login" in facts:
        login = facts["login"]
        rows.append(_row("scheduler.login", "info" if login is None else "pass" if login else warning,
                         "Automatic login setting could not be read" if login is None else
                         "Logs in automatically after restart" if login else "Doesn't log in automatically after restart",
                         "Setting could not be read" if login is None else "" if login else
                         "After a restart, airship's services stay stopped until this user logs in",
                         "turn on automatic login in System Settings → Users & Groups, or log in after each restart (FileVault prevents automatic login)" if login is False else None))
    return rows


def _mesh(cfg):
    rows = []
    entries = [inventory.get(cfg, hid) for hid in inventory._routable_ids(cfg)]
    for host in entries:
        if host.id == cfg.self_id:
            continue
        result = transport.call(cfg, host.id, ["version"])
        remedy = f"airship host deploy {host.id}"
        rows.append(_row(f"mesh.{cfg.self_id}.{host.id}", "pass" if result.ok else "fail", f"{cfg.self_id} → {host.id}", remedy=remedy))
        if not result.ok:
            continue
        remote = str((result.data or {}).get("version", ""))
        if remote and remote != VERSION:
            rows.append(_row(f"mesh.{host.id}.version", "fail" if remote.split(".")[0] != VERSION.split(".")[0] else "warn", f"{host.id} version {remote} differs from {VERSION}", remedy=remedy))
        # host check uses transport's terminal, read-only doctor hop to each peer.
        # No --mesh or other doctor flags are allowed on that forwarded hop.
        for peer in entries:
            if peer.id == host.id:
                continue
            if peer.id == cfg.self_id and not peer.ssh:
                continue
            result = transport.call(cfg, host.id, ["host", "check", peer.id])
            report = (result.data or {}).get("hosts", {}).get(peer.id)
            error = (report or {}).get("error") or result.error or {}
            unreachable = error.get("kind") == "unreachable"
            answered = isinstance(report, dict) and not error
            route = f"mesh.{host.id}.{peer.id}"
            rows.append(_row(route, "fail" if unreachable else "pass",
                             f"{host.id} → {peer.id}", "Peer is unreachable" if unreachable else "Peer is reachable",
                             "make the SSH alias resolve on every host" if unreachable else None))
            if answered:
                # ASSUMED(Mesh reports retain peer warnings and waits as well as failures.)
                for raw in report.get("checks", []):
                    if raw.get("level") not in ("fail", "warn", "wait"):
                        continue
                    check = Check.from_json(raw)
                    check.id = f"{route}.{check.id}"
                    check.area = "mesh"
                    check.title = f"{host.id} → {peer.id}: {check.title}"
                    rows.append(check)
            elif not unreachable:
                rows.append(_row(f"{route}.check", "fail", f"{host.id} → {peer.id}: host check could not complete",
                                 error.get("message", "Peer returned no check report"), error.get("hint")))
    return rows


def doctor(ctx, mesh: bool = False, canary: bool = False, repair: bool = False, *, live: bool = False, strict: bool = False) -> Report:
    from ..host import platform, scheduler, tmux
    rows = []
    if repair:
        from ..core import policy
        policy.require_operator(ctx, True)
    try:
        cfg = ctx.cfg
    except errors.AirshipError as exc:
        rows.append(_row("config.invalid", "fail", "Configuration is invalid", str(exc)))
        cfg = None
    rows.append(_row("init" if store.read_json(paths.install_file(), {}).get("initialized") else "init.missing",
                     "pass" if store.read_json(paths.install_file(), {}).get("initialized") else "fail",
                     "airship is initialized" if store.read_json(paths.install_file(), {}).get("initialized") else "airship is not initialized", remedy="airship init"))
    rows.append(platform.python_status())
    python = inventory.get(cfg, cfg.self_id).python if cfg else None
    wrapper_remedy = "rerun the installer with --python /path/to/python3.12 (or airship host deploy <id> on a worker)"
    if not python and paths.bin_wrapper().is_file():
        for line in paths.bin_wrapper().read_text().splitlines():
            if line.startswith("exec "):
                try:
                    python = shlex.split(line)[1]
                except (ValueError, IndexError):
                    pass
                break
    if python:
        stub = sys.platform == "darwin" and python == "/usr/bin/python3" and not _developer_tools()
        usable = None if stub else _probe_python(python)
        rows.append(_row("python.stub" if stub else "python.wrapper", "pass" if usable else "fail",
                         "Wrapper interpreter works" if usable else "Wrapper Python is missing, too old or a developer-tools stub",
                         python, wrapper_remedy))
    version = tmux.version()
    rows.append(_row("tmux.version", "pass" if version and version >= (3, 2) else "fail",
                     "tmux ≥ 3.2" if version and version >= (3, 2) else "tmux is too old" if version else "tmux is not installed",
                     ".".join(map(str, version)) if version else "not installed", "install tmux 3.2 or newer"))
    for name in runtimes.names():
        try:
            tool = runtimes.get(name).check()
            title = f"{name} {tool.version or 'is installed'}" if tool.installed else f"{name} is not installed"
            rows.append(_row(f"runtime.{name}", "pass" if tool.installed else "warn", title, tool.path or "", tool.remedy))
            if tool.installed and cfg:
                settings = config.resolved(cfg).get("models", {}).get(name, {})
                selected = {v.get("model") for v in settings.values() if isinstance(v, dict) and v.get("model")}
                if selected:
                    roster = {m.id for m in runtimes.get(name).roster()}
                    for model in selected - roster:
                        rows.append(_row(f"runtime.{name}.model", "warn", f"Configured model {model} is absent from {name} roster"))
            if tool.installed and runtimes.get(name).caps.hooks and runtimes.get(name).probe().get("hooks_blocked") is True:
                rows.append(_row(f"{name}_hooks_blocked", "fail", "Managed settings block session hooks",
                                 "Units run in screen-only mode; refresh is unavailable",
                                 "ask the administrator to allow per-session hooks"))
            if tool.installed:
                from ..runtimes.setup import _login_check
                rows.append(_login_check(name, cfg.self_id if cfg else ctx.host_id))
        except (errors.AirshipError, OSError) as exc:
            rows.append(_row(f"runtime.{name}", "warn", f"Cannot probe {name}", str(exc)))
    schedule = scheduler.status()
    rows.append(_row("scheduler", "pass" if schedule.get("installed") else "info", "Scheduler installed" if schedule.get("installed") else "Scheduler is not installed",
                     f"backend: {schedule.get('backend') or 'none'}", "airship init (without --no-scheduler)"))
    rows.extend(_power_rows(platform.power_status(login=schedule.get("backend") == "launchd")))
    if schedule.get("backend") == "systemd":
        try:
            proc = subprocess.run(["loginctl", "show-user", str(os.getuid()), "--property=Linger", "--value"], stdin=subprocess.DEVNULL,
                                  capture_output=True, text=True, timeout=5)
            if proc.returncode or proc.stdout.strip() != "yes":
                rows.append(_row("scheduler.linger", "warn", "User services may stop at logout", remedy="ask an administrator to enable loginctl lingering for this user"))
        except (OSError, subprocess.TimeoutExpired):
            rows.append(_row("scheduler.linger", "warn", "Cannot check user lingering"))
    if cfg:
        host = inventory.get(cfg, cfg.self_id)
        rows.append(_row("permissions", "warn" if host.mode == "unattended" else "pass", f"Permission mode: {PERMISSION_LABELS[host.mode].lower()}",
                         remedy=f"airship host set {host.id} --permissions ask"))
        for key in cfg.raw.keys() - config.DEFAULTS.keys() - {"operator"}:
            rows.append(_row("config.unknown", "warn", f"Unknown configuration key: {key}"))
        if paths.host_file().exists():
            doc = store.read_json(paths.host_file(), {})
            try:
                config._validate_host_doc(doc, identity=False)
                rows.append(_row("config.digest", "pass", "host.json digest matches"))
            except errors.AirshipError as exc:
                rows.append(_row("config.digest", "fail", "host.json validation failed", str(exc), "airship config push"))
        stale = [hid for hid, record in store.read_json(paths.state_dir() / "hosts.json", {}).items() if record.get("stale")]
        if stale:
            if repair and not cfg.implicit:
                stale = config._push(cfg, stale)["stale"]
            rows.append(_row("config.stale", "warn" if stale else "pass", "Pending config pushes: " + ", ".join(stale) if stale else "Configuration is up to date", remedy="airship config push"))
        if mesh:
            rows.extend(_mesh(cfg))
        if repair:
            from ..core import state
            from ..core import policy
            policy.require_operator(ctx, True)
            recovered = []
            for pane in tmux.managed(cfg).panes():
                if pane.unit and state.get(pane.unit) is None:
                    tags = dict(pane.tags)
                    tags.update(name=pane.unit, host=cfg.self_id, pane_id=pane.pane_id, pane_pid=pane.pane_pid,
                                server=pane.server, socket=pane.socket, target=pane.target, dir=pane.cwd)
                    state.update(pane.unit, **{k: v for k, v in tags.items() if k != "name"})
                    recovered.append(pane.unit)
            rows.append(_row("state.repair", "pass", f"Recovered {len(recovered)} unit states", ", ".join(recovered)))
        if canary:
            from .tour import tour
            for name in runtimes.names() if live else ["stub"]:
                result = tour(ctx, runtime=name)
                for step in result["steps"]:
                    rows.append(_row(f"canary.{name}.{_slug(step['name'])}", "pass" if step["ok"] else "fail",
                                     f"{name} canary: {step['name']} ({step['ms']} ms)", step.get("detail") or "",
                                     "airship tour --runtime " + name))
    for record in store.read_json(paths.install_file(), {}).get("outside", []):
        name = record.get("path")
        if not name or record.get("kind") in ("claude_trust", "transcript", "session", "cron", "ref", "branch"):
            continue
        p = Path(name).expanduser()
        exists = p.exists() or p.is_symlink()
        unchanged = exists and (not record.get("digest") or _matches_digest(p, record["digest"]))
        rows.append(_row("install.file", "pass" if unchanged else "warn",
                         "Recorded outside file is unchanged" if unchanged else "Recorded outside file is changed" if exists else "Recorded outside file is missing", str(p)))
    if os.environ.get("AIRSHIP_TEST") != "1" and any(k.startswith("AIRSHIP_TEST_") for k in os.environ):
        rows.append(_row("test.seams", "warn", "Test settings are present and ignored"))
    if strict:
        for row in rows:
            if row.level == "warn":
                row.level = "fail"
    return Report(checks=rows)


def _developer_tools():
    try:
        return subprocess.run(["xcode-select", "-p"], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                              stderr=subprocess.DEVNULL, timeout=5).returncode == 0
    except (OSError, subprocess.TimeoutExpired):
        return False


def _refuse_on_fail(report: dict) -> dict:
    """A failing verdict exits 6 `requirement_missing` with the whole report in `data`, so scripts
    and the app can branch on the exit code and still read every check."""
    if report.get("verdict") != "fail":
        return report
    failed = [c for c in report.get("checks", []) if c.get("level") == "fail"]
    first = next((c.get("remedy") for c in failed if c.get("remedy")), None)
    raise errors.AirshipError("refused", f"doctor found {len(failed)} problem(s)", code="requirement_missing",
                              hint=first, data=report, details={"failed": [c.get("id") for c in failed]})


def cmd_doctor(ctx: Ctx, a: argparse.Namespace) -> dict:
    if getattr(a, "host", None) == "all":
        argv = ["doctor"]
        for flag in ("mesh", "canary", "repair", "live", "strict"):
            if getattr(a, flag, False):
                argv.append("--" + flag)
        results = transport.fanout(ctx.cfg, inventory._routable_ids(ctx.cfg), argv)
        checks, unavailable, unreachable = [], {}, []
        for host, result in results.items():
            error = result.error or {}
            answered = (result.ok or (error.get("code") == "requirement_missing"
                        and isinstance(result.data, dict) and isinstance(result.data.get("checks"), list)))
            if answered:
                for raw in (result.data or {}).get("checks", []):
                    row = Check.from_json(raw)
                    row.id, row.area = f"{host}.{row.id}", host
                    row.title = f"{host}: {row.title}"
                    checks.append(row)
            else:
                unavailable[host] = error
                if error.get("kind") == "unreachable":
                    unreachable.append(host)
                    checks.append(_row(f"{host}.unreachable", "fail", f"{host} is unreachable",
                                       error.get("message"), error.get("hint")))
                else:
                    checks.append(_row(f"{host}.error", "fail", f"{host}: {error.get('message', 'doctor could not run')}",
                                       remedy=error.get("hint")))
        report = Report(checks=checks).to_json()
        if unavailable:
            raise errors.AirshipError("partial", "some hosts could not be checked", data=report,
                                      details={"unreachable": unreachable, "hosts": unavailable})
        return _refuse_on_fail(report)
    return _refuse_on_fail(doctor(ctx, a.mesh, a.canary, a.repair, live=a.live, strict=a.strict).to_json())
