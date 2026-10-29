"""Stable service ownership for the managed tmux server, without restarting live panes."""

from __future__ import annotations

import os
import plistlib
import re
import shutil
from pathlib import Path
from typing import TYPE_CHECKING

from .. import errors, paths, store, util
from . import platform, procs, scheduler, tmux

if TYPE_CHECKING:
    import argparse
    from ..context import Ctx

HOSTING = ("app", "launchd", "systemd", "cli")
APP_BUNDLE_ID = f"{platform.BUNDLE_PREFIX}.app"
# The LaunchAgent that hosts the tmux server when the CLI (not the app) owns it.
TMUX_SERVICE_LABEL = f"{platform.BUNDLE_PREFIX}.tmux"


def _metadata(server) -> dict:
    data = store.read_json(paths.install_file(), {}).get("tmux", {})
    return data if data.get("socket") == server.socket_path else {}


def _save(server, **values) -> None:
    def update(doc):
        doc.setdefault("version", 1)
        prior = doc.get("tmux", {})
        doc["tmux"] = {**(prior if prior.get("socket") == server.socket_path else {}),
                       "socket": server.socket_path, **values}
    store.update_json(paths.install_file(), update)


def _service(server) -> dict | None:
    return next((r for r in reversed(scheduler._records()) if r.get("purpose") == "tmux"
                 and r.get("socket") == server.socket_path and not r.get("retired")), None)


def _pid(server) -> int | None:
    p = tmux._invoke(server._sock, ["display-message", "-p", "#{pid}"])
    value = p.out.strip()
    return int(value) if p.ok and value.isdigit() else None


def _service_owns(entry: dict, pid: int) -> bool:
    if scheduler._services_disabled():
        return False
    if entry["kind"] == "launchd":
        p = util.run(["launchctl", "print", f"gui/{os.getuid()}/{entry['label']}"], timeout=5)
        match = re.search(r"^\s*pid = ([0-9]+)\s*$", p.out, re.M)
        service_pid = int(match.group(1)) if p.ok and match else None
    else:
        p = util.run(["systemctl", "--user", "show", "--property=MainPID", "--value", entry["label"]], timeout=5)
        service_pid = int(p.out.strip()) if p.ok and p.out.strip().isdigit() else None
    return bool(service_pid and (service_pid == pid or service_pid in procs.ancestors(pid, procs.proc_table())))


def _status(server) -> dict:
    running = server.running()
    pid = _pid(server) if running else None
    meta = _metadata(server)
    service = _service(server)
    owner = meta.get("hosted_by") if pid is not None and meta.get("pid") == pid else None
    desired = meta.get("desired_owner") or (service or {}).get("owner") or "cli"
    if owner is None:
        candidates = [r for r in scheduler._records() if r.get("purpose") == "tmux"
                      and r.get("socket") == server.socket_path]
        actual = next((r for r in candidates if pid is not None and _service_owns(r, pid)), None)
        owner = actual["owner"] if actual else ("cli" if running else desired)
    pending = running and (owner != desired or
                           (meta.get("pid") == pid and bool(meta.get("definition_pending"))))
    install = store.read_json(paths.install_file(), {})
    return {"socket": server.socket_path, "running": running, "pid": pid, "hosted_by": owner,
            "service": service.get("label") if service else None, "rehost_pending": bool(pending),
            "services_pending": any(install.get(k, False)
                                    for k in ("scheduler_pending", "label_migration_pending"))}


def status() -> dict:
    return _status(tmux.managed())


# Bump when `_configure` changes, so a server that is already running picks the new options up.
CONFIG_REV = 2


def _configure(server) -> None:
    # Clients embed the pane in their own chrome, so tmux itself stays invisible: no status line, no
    # Esc delay in the runtimes' TUIs, focus reporting through, and the wheel scrolls pane history
    # (copy mode) instead of reaching the runtime as arrow keys that cycle its prompt history.
    opts = {"window-size": "latest", "aggressive-resize": "on", "set-clipboard": "on",
            "allow-passthrough": "on", "history-limit": str(tmux._settings().get("history_limit", 50000)),
            "status": "off", "escape-time": "10", "focus-events": "on", "mouse": "on"}
    for k, v in opts.items():
        # allow-passthrough first appeared after the minimum supported tmux version.
        p = tmux._invoke(server._sock, ["set-option", "-g", k, v])
        if not p.ok and not (k == "allow-passthrough" and "invalid option" in p.err):
            raise errors.internal(f"cannot set tmux option {k}: {util.one_line(p.err)}")
    p = tmux._invoke(server._sock, ["show-options", "-sv", "terminal-features"])
    if "xterm-256color:clipboard" not in p.out:
        tmux._checked(server._sock, ["set-option", "-as", "terminal-features", ",xterm-256color:clipboard"])


def _activate(entry: dict, *, reload: bool = False) -> None:
    scheduler._require_service_access()
    if entry["kind"] == "launchd":
        target = f"gui/{os.getuid()}/{entry['label']}"
        if reload:
            util.run(["launchctl", "bootout", target], timeout=10)
        if not util.run(["launchctl", "print", target], timeout=5).ok:
            scheduler._run(["launchctl", "bootstrap", f"gui/{os.getuid()}", entry["path"]])
        scheduler._run(["launchctl", "kickstart", target])
    else:
        if reload:
            util.run(["systemctl", "--user", "stop", entry["label"]], timeout=10)
        scheduler._run(["systemctl", "--user", "daemon-reload"])
        scheduler._run(["systemctl", "--user", "enable", entry["label"]])
        scheduler._run(["systemctl", "--user", "start", entry["label"]])


def _ensure(server) -> dict:
    paths.ensure_layout()
    with store.locked(store.lock_path(paths.install_file())):
        if server.running():
            st = _status(server)
            meta = _metadata(server)
            if meta.get("configured_pid") != st["pid"] or meta.get("configured_rev") != CONFIG_REV:
                _configure(server)
                _save(server, pid=st["pid"], hosted_by=st["hosted_by"], configured_pid=st["pid"], configured_rev=CONFIG_REV)
            return _status(server)
        ver = tmux.version()
        if ver is None or ver < tmux.MIN_VERSION:
            raise errors.refused("tmux 3.2 or newer is required", "requirement_missing",
                                 hint="install tmux 3.2 or newer, then retry")
        meta = _metadata(server)
        # Retired services must be removed before they can race the new owner for the socket.
        for old in scheduler._records():
            if old.get("purpose") == "tmux" and old.get("socket") == server.socket_path and old.get("retired"):
                if not scheduler._remove(old):
                    raise errors.refused("a previous tmux service was edited; remove it before rehosting",
                                         "requirement_missing", details={"path": old["path"]})
        entry = _service(server)
        if entry:
            _activate(entry, reload=bool(meta.get("definition_pending")))
            owner = entry["owner"]
        else:
            exe = shutil.which("tmux")
            if exe is None:
                raise errors.refused("tmux is not installed", "requirement_missing")
            util.spawn_detached([exe, *server._sock, "-f", "/dev/null", "-D"],
                                paths.log_file("tmux-server.log"), cwd=paths.home())
            owner = "cli"
        for _ in range(30):
            if server.running():
                _configure(server)
                pid = _pid(server)
                _save(server, pid=pid, configured_pid=pid, configured_rev=CONFIG_REV, hosted_by=owner,
                      desired_owner=owner, definition_pending=False)
                return _status(server)
            util.sleep(0.1)
        # A registered service failing must never silently transfer macOS privacy attribution.
        last = _last_log_line(paths.log_file("tmux-server.log"))
        raise errors.not_ready("the tmux server did not start within 3 seconds" + (f": {last}" if last else ""), "timeout",
                               hint=f"inspect {paths.log_file('tmux-server.log')}",
                               details={"last_log_line": last} if last else None)


def _last_log_line(path) -> str | None:
    try:
        lines = [line.strip() for line in Path(path).read_text(errors="replace").splitlines() if line.strip()]
    except OSError:
        return None
    return util.one_line(lines[-1]) if lines else None


def ensure() -> dict:
    return _ensure(tmux.managed())


def _app(explicit: str | None = None) -> tuple[str, str]:
    """The app executable and its tmux service label (`<bundle id>.tmux`, which the app derives
    the same way). `explicit` is an Airship.app path from --app; a copy on a mounted disk image
    or under Gatekeeper translocation is refused because launchd could not relaunch it."""
    if explicit:
        root = Path(explicit).expanduser()
        if root.suffix != ".app" or not (root / "Contents/MacOS/Airship").is_file():
            raise errors.usage(f"not an Airship.app bundle: {root}", "invalid_value")
        resolved = str(root.resolve())
        if resolved.startswith("/Volumes/") or "/AppTranslocation/" in resolved:
            raise errors.refused("Airship.app must be copied to Applications before it can host the tmux server",
                                 "requirement_missing", hint="move Airship.app to /Applications, then run airship server rehost app")
        candidates = (root,)
    else:
        candidates = (Path.home() / "Applications/Airship.app", Path("/Applications/Airship.app"))
    for root in candidates:
        exe = root / "Contents/MacOS/Airship"
        if exe.is_file() and os.access(exe, os.X_OK):
            try:
                with (root / "Contents/Info.plist").open("rb") as fh:
                    label = plistlib.load(fh).get("CFBundleIdentifier", APP_BUNDLE_ID)
            except (OSError, ValueError, plistlib.InvalidFileException):
                label = APP_BUNDLE_ID
            return str(exe), label + ".tmux"
    raise errors.refused("Airship.app is not installed in Applications", "requirement_missing",
                         hint="move Airship.app to /Applications, then run airship server rehost app (or pass --app PATH)")


def rehost(owner: str, app: str | None = None) -> dict:
    if owner not in HOSTING:
        raise errors.usage(f"unknown tmux host: {owner!r}", "invalid_value")
    if owner != "cli":
        scheduler._require_service_access()
    if owner in ("app", "launchd") and platform.os_name() != "macos":
        raise errors.refused(f"{owner} hosting requires macOS", "requirement_missing")
    if owner == "systemd" and scheduler.backend() != "systemd":
        raise errors.refused("systemd user services are unavailable", "requirement_missing")
    server = tmux.managed()
    entry = None
    if owner != "cli":
        exe = shutil.which("tmux")
        if not exe:
            raise errors.refused("tmux is not installed", "requirement_missing")
        argv = [exe, *server._sock, "-f", "/dev/null", "-D"]
        if owner in ("app", "launchd"):
            label = TMUX_SERVICE_LABEL
            if owner == "app":
                app, label = _app(app)
                argv = [app, "--tmux-server"]
            path = Path.home() / "Library/LaunchAgents" / f"{label}.plist"
            log = str(Path.home() / "Library/Logs/Airship/tmux-server.log") if owner == "app" else None
            env = {"AIRSHIP_TMUX_SOCKET": server.socket_path if "/" in server.name else server.name,
                   "TMUX_TMPDIR": str(Path(server.socket_path).parent.parent)}
            data = scheduler._launch_plist(label, argv, environment=env, log=log)
        else:
            label = "airship-tmux"
            path = Path.home() / ".config/systemd/user/airship-tmux.service"
            data = ("[Unit]\nDescription=airship tmux server\n[Service]\nType=simple\n" +
                    "Environment=" + scheduler._unit_arg(f"AIRSHIP_HOME={paths.home()}") + "\n" +
                    "Environment=" + scheduler._unit_arg(f"PATH={platform.base_path()}") + "\n" +
                    "Environment=" + scheduler._unit_arg(f"TMUX_TMPDIR={Path(server.socket_path).parent.parent}") + "\n" +
                    "ExecStart=" + " ".join(map(scheduler._unit_arg, argv)) + "\n" +
                    "Restart=always\nRestartSec=5s\n[Install]\nWantedBy=default.target\n").encode()
        entry = {"kind": "systemd" if owner == "systemd" else "launchd", "purpose": "tmux",
                 "label": label, "owner": owner, "socket": server.socket_path, "path": str(path)}
    paths.ensure_layout()
    with store.locked(store.lock_path(paths.install_file())):
        scheduler.migrate_labels()
        before = _status(server)
        previous = _service(server)
        unchanged = bool(entry and previous and previous.get("path") == entry["path"] and
                         previous.get("digest") == util.sha256_bytes(data) and
                         Path(entry["path"]).is_file() and util.sha256_file(entry["path"]) == previous["digest"])
        if previous and (not entry or previous.get("path") != entry["path"]):
            if before["running"]:
                scheduler._forget(previous)
                scheduler._record({**previous, "retired": True})
            elif not scheduler._remove(previous):
                raise errors.refused("the old tmux service was edited; remove it before rehosting",
                                     "requirement_missing", details={"path": previous["path"]})
        if entry and not unchanged:
            if owner == "app":
                (Path.home() / "Library/Logs/Airship").mkdir(parents=True, exist_ok=True)
            scheduler._write(Path(entry["path"]), data, entry)
        meta = _metadata(server)
        still_pending = entry and meta.get("desired_owner") == owner and meta.get("definition_pending")
        _save(server, pid=before["pid"], hosted_by=before["hosted_by"], desired_owner=owner,
              definition_pending=bool(before["running"] and
                                      (before["hosted_by"] != owner or (entry and not unchanged) or still_pending)))
        result = _status(server)
        result["files_outside_home"] = [r["path"] for r in store.read_json(paths.install_file(), {}).get("outside", [])
                                        if r.get("purpose") == "tmux" and r.get("path")]
        return result


def cmd_server_status(ctx: Ctx, a: argparse.Namespace) -> dict:
    ver = tmux.version()
    return {"version": ".".join(map(str, ver)) if ver else None, "server": status(),
            "watched": [{"name": s.name, "socket": s.socket_path, "running": s.running(),
                         "panes": len(s.panes())} for s in tmux.watched(ctx.cfg)]}


def cmd_server_ensure(ctx: Ctx, a: argparse.Namespace) -> dict:
    return ensure()


def cmd_server_rehost(ctx: Ctx, a: argparse.Namespace) -> dict:
    if getattr(a, "app", None) and a.owner != "app":
        raise errors.usage("--app applies only to `server rehost app`", "bad_args")
    return rehost(a.owner, getattr(a, "app", None))
