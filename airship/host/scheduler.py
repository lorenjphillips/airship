"""User tick schedules, with ownership recorded for precise removal."""

from __future__ import annotations

import os
import plistlib
import shlex
import shutil
from pathlib import Path

from .. import config, errors, paths, store, util
from . import platform, tmux

BACKENDS = ("launchd", "systemd", "cron")


def _services_disabled() -> bool:
    # Unit tests may inject a simulated runner; native service managers stay forbidden.
    return config._test_services_disabled() and util._runner is util._system_run


def _require_service_access() -> None:
    if _services_disabled():
        raise errors.refused("system services are disabled in test mode", "requirement_missing",
                             hint="use airship init --no-scheduler; test services with an injected runner")


def backend() -> str:
    if platform.os_name() == "macos":
        return "launchd"
    if not _services_disabled() and platform.os_name() == "linux" and shutil.which("systemctl"):
        if util.run(["systemctl", "--user", "show-environment"], timeout=5).ok:
            return "systemd"
    return "cron"


def _run(argv, *, input=None):
    _require_service_access()
    p = util.run(argv, input=input, timeout=15)
    if not p.ok:
        raise errors.internal(f"{argv[0]} failed: {util.one_line(p.err or p.out)}",
                              details={"exit": p.rc})
    return p


def _records() -> list[dict]:
    return store.read_json(paths.install_file(), {}).get("outside", [])


def _record(entry: dict) -> None:
    def update(doc):
        doc.setdefault("version", 1)
        rows = doc.setdefault("outside", [])
        rows[:] = [r for r in rows if (r.get("kind"), r.get("path"), r.get("label")) !=
                   (entry.get("kind"), entry.get("path"), entry.get("label"))]
        rows.append(entry)
    store.update_json(paths.install_file(), update)


def _forget(entry: dict) -> None:
    def update(doc):
        doc["outside"] = [r for r in doc.get("outside", []) if r != entry]
    store.update_json(paths.install_file(), update)


def _write(path: Path, data: bytes, entry: dict) -> dict:
    # Keep edited definitions rather than silently deleting them during uninstall.
    with store.locked(store.lock_path(paths.install_file())):
        previous = next((r for r in _records() if r.get("path") == str(path)), {})
        if path.is_symlink() or path.exists() and (
                not path.is_file() or util.sha256_file(path) not in
                (previous.get("digest", "").removeprefix("sha256:"), util.sha256_bytes(data))):
            raise errors.refused("service definition was edited: " + str(path), "requirement_missing")
        store.write_bytes(path, data)
        entry = {**entry, "path": str(path), "digest": util.sha256_bytes(data), "written_at": util.now()}
        _record(entry)
        return entry


def _unit_arg(text: str) -> str:
    # systemd is not a shell: quote spaces, escape specifiers and environment expansion.
    return '"' + text.replace("\\", "\\\\").replace('"', '\\"').replace("%", "%%").replace("$", "$$").replace("\n", "\\n").replace("\r", "\\r") + '"'


def _launch_plist(label: str, argv: list[str], *, period: int | None = None,
                  environment: dict | None = None, log: str | None = None) -> bytes:
    log = log or str(paths.log_file("scheduler.log" if period is not None else "tmux-server.log"))
    doc = {"Label": label, "ProgramArguments": argv,
           "EnvironmentVariables": {"PATH": platform.base_path(), "AIRSHIP_HOME": str(paths.home()),
                                    **(environment or {})},
           "StandardOutPath": log, "StandardErrorPath": log}
    if period is not None:
        doc["StartInterval"] = period
    else:
        doc.update(RunAtLoad=True, KeepAlive=True, ProcessType="Interactive", ThrottleInterval=10)
    return plistlib.dumps(doc, sort_keys=True)


def _cron_lines() -> list[str]:
    _require_service_access()
    p = util.run(["crontab", "-l"], timeout=10)
    if p.ok:
        return p.out.splitlines()
    if p.rc == 1 and (not p.err.strip() or "no crontab" in p.err.lower()):
        return []
    raise errors.internal(f"cannot read crontab: {util.one_line(p.err)}")


def _cron_schedule(period: int) -> str | None:
    if period % 60 == 0 and 1 <= period // 60 <= 59 and 60 % (period // 60) == 0:
        return f"*/{period // 60} * * * *"
    if period % 3600 == 0 and 1 <= period // 3600 <= 23 and 24 % (period // 3600) == 0:
        return f"0 */{period // 3600} * * *"
    if period == 86400:
        return "0 0 * * *"
    return None


def _cron_command(period: int, argv: list[str]) -> tuple[str, str]:
    command = shlex.join(argv)
    schedule = _cron_schedule(period)
    if schedule is None:
        # Cron wakes once a minute. This finite batch covers that minute's epoch-aligned
        # slots, including subminute intervals, without a persistent scheduling process.
        script = ("now=$(date +%s); second=$((now % 60)); minute=$((now - second)); "
                  f"offset=$((({period} - minute % {period}) % {period})); "
                  'while [ "$offset" -lt 60 ]; do delay=$((offset - second)); '
                  'if [ "$delay" -ge 0 ] || [ "$offset" -eq 0 ]; then '
                  '[ "$delay" -ge 0 ] || delay=0; '
                  f'(sleep "$delay"; exec {command}) & fi; '
                  f'offset=$((offset + {period})); done; wait')
        command = shlex.join(["/bin/sh", "-c", script])
        schedule = "* * * * *"
    return schedule, command.replace("%", "\\%")


def _remove(entry: dict) -> bool:
    _require_service_access()
    if entry["kind"] == "cron":
        lines = _cron_lines()
        kept = [line for line in lines if not line.endswith(entry["label"])]
        if kept != lines:
            _run(["crontab", "-"], input="\n".join(kept) + ("\n" if kept else ""))
        _forget(entry)
        return True
    path = Path(entry["path"])
    if path.exists() and (entry.get("digest") or "").removeprefix("sha256:") != util.sha256_file(path):
        return False
    if entry["kind"] == "launchd":
        util.run(["launchctl", "bootout", f"gui/{os.getuid()}/{entry['label']}"], timeout=10)
    elif entry["kind"] == "systemd":
        if path.suffix in (".timer", ".service"):
            util.run(["systemctl", "--user", "disable", "--now", path.name], timeout=10)
    with store.locked(store.lock_path(paths.install_file())):
        path.unlink(missing_ok=True)
    _forget(entry)
    return True


def install(argv_by_period: dict[int, list[str]]) -> list[str]:
    for period, argv in argv_by_period.items():
        if isinstance(period, bool) or not isinstance(period, int) or period <= 0:
            raise errors.usage("scheduler periods must be positive integer seconds", "invalid_value")
        if not argv or any(not isinstance(a, str) or "\0" in a for a in argv) or not Path(argv[0]).is_absolute():
            raise errors.usage("scheduler commands require an absolute executable path", "invalid_value")
    _require_service_access()
    kind = backend()
    paths.ensure_layout()
    written = []
    # A tick holds this lock through every state write. Acquire it BEFORE install.json:
    # ticks may ensure/rehost the tmux server and need that manifest lock themselves.
    # launchd bootout can signal the job and its process group; never unload mid-tick.
    with store.locked(paths.state_dir() / "tick.lock"), store.locked(store.lock_path(paths.install_file())):
        previous = [r for r in _records() if r.get("purpose") == "scheduler"]
        migrate_labels()
        live_server = tmux.managed().running()
        if live_server and any(r["kind"] != kind for r in previous):
            # Changing backend still needs a stopped server.
            store.update_json(paths.install_file(), lambda d: {**d, "scheduler_pending": True})
            return [r["path"] for r in previous]
        previous = [r for r in _records() if r.get("purpose") == "scheduler"]
        if kind == "cron":
            host_id = config.load().self_id
            label = f"# airship:{host_id}"
            # Only replace our exact tag. Other hosts and unrelated jobs are retained.
            labels = {r["label"] for r in previous if r["kind"] == "cron"} | {label}
            lines = [line for line in _cron_lines() if not any(line.endswith(t) for t in labels)]
            prefix = ["env", f"AIRSHIP_HOME={paths.home()}", f"PATH={platform.base_path()}"]
            for period, argv in sorted(argv_by_period.items()):
                schedule, command = _cron_command(period, [*prefix, *argv])
                lines.append(f"{schedule} {command} {label}")
            _run(["crontab", "-"], input="\n".join(lines) + ("\n" if lines else ""))
            for r in previous:
                if r["kind"] == "cron":
                    _forget(r)
            # One record holds every cron entry, since they share a single tag.
            if argv_by_period:
                rows = [{"period": p, "argv": a, "path": "crontab"} for p, a in sorted(argv_by_period.items())]
                _record({"kind": kind, "purpose": "scheduler", "path": "crontab", "label": label,
                         "entries": rows, "written_at": util.now()})
                written.append("crontab")
        else:
            for period, argv in sorted(argv_by_period.items()):
                stem = "tick-fast" if "--fast" in argv else "tick"
                if any(r.get("stem") == stem and r.get("period") != period and r.get("path") in written
                       for r in _records() if r.get("purpose") == "scheduler"):
                    stem += f"-{period}"
                entry = {"kind": kind, "purpose": "scheduler", "period": period, "argv": argv, "stem": stem}
                if kind == "launchd":
                    # Retain an existing legacy tick label while the server is live.
                    # Reloading that tick is safe; renaming services remains deferred.
                    legacy = next((r for r in previous if _legacy_label(r.get("label"))
                                   and r["label"].rsplit(".", 1)[-1] == stem), None) if live_server else None
                    label = legacy["label"] if legacy else f"{platform.BUNDLE_PREFIX}.{stem}"
                    path = Path(legacy["path"]) if legacy else Path.home() / "Library/LaunchAgents" / f"{label}.plist"
                    old = next((r for r in previous if r.get("path") == str(path)), None)
                    data = _launch_plist(label, argv, period=period)
                    if old and path.is_file() and old.get("digest") == util.sha256_file(path) == util.sha256_bytes(data):
                        written.append(str(path))
                        continue
                    if old:
                        if not _remove(old):
                            raise errors.refused("service definition was edited: " + str(path), "requirement_missing")
                    _write(path, data, {**entry, "label": label})
                    written.append(str(path))
                    _run(["launchctl", "bootstrap", f"gui/{os.getuid()}", str(path)])
                else:
                    base = Path.home() / ".config/systemd/user"
                    label = f"airship-{stem}"
                    service = base / f"{label}.service"
                    timer = base / f"{label}.timer"
                    data = ("[Unit]\nDescription=airship tick\n[Service]\nType=oneshot\n" +
                            "Environment=" + _unit_arg(f"AIRSHIP_HOME={paths.home()}") + "\n" +
                            "Environment=" + _unit_arg(f"PATH={platform.base_path()}") + "\n" +
                            "ExecStart=" + " ".join(map(_unit_arg, argv)) + "\n")
                    _write(service, data.encode(), {**entry, "label": label})
                    timer_data = (f"[Unit]\nDescription=airship tick timer\n[Timer]\nOnBootSec={period}s\n"
                                  f"OnUnitActiveSec={period}s\nAccuracySec=1s\nUnit={label}.service\n"
                                  "[Install]\nWantedBy=timers.target\n")
                    _write(timer, timer_data.encode(), {**entry, "label": label})
                    written += [str(service), str(timer)]
            if kind == "systemd":
                _run(["systemctl", "--user", "daemon-reload"])
                for path in written:
                    if path.endswith(".timer"):
                        _run(["systemctl", "--user", "enable", "--now", Path(path).name])
                        # Restart only the timer. The oneshot service is never restarted.
                        _run(["systemctl", "--user", "restart", Path(path).name])
            for old in previous:
                if old.get("path") not in written:
                    _remove(old)
        if kind == "cron":
            for old in previous:
                if old["kind"] != "cron":
                    _remove(old)
        if any(r["kind"] == "systemd" and r.get("path") not in written for r in previous):
            _run(["systemctl", "--user", "daemon-reload"])
        store.update_json(paths.install_file(), lambda d: {**d, "scheduler_pending": False})
    return written


def _legacy_label(label) -> bool:
    return isinstance(label, str) and any(label.startswith(p + ".") for p in platform.LEGACY_BUNDLE_PREFIXES)


def migrate_labels() -> list[str]:
    """Retire LaunchAgents registered under an earlier label prefix (bootout, delete, forget).

    Deferred while the managed server is running. Otherwise runs before replacements
    are written. Recorded entries go through `_remove`; an unrecorded plist is removed only when
    it is a plist whose Label carries the legacy prefix. Returns the removed paths."""
    # Called by both scheduler install and server rehost. The latter used to
    # unload legacy tmux services BEFORE checking whether their server was live.
    if tmux.managed().running():
        legacy = any(r.get("kind") == "launchd" and _legacy_label(r.get("label")) for r in _records())
        agents = Path.home() / "Library/LaunchAgents"
        legacy = legacy or any(any(agents.glob(f"{prefix}.*.plist")) for prefix in platform.LEGACY_BUNDLE_PREFIXES)
        store.update_json(paths.install_file(), lambda d: {**d, "label_migration_pending": legacy})
        return []
    removed = []
    for entry in list(_records()):
        if entry.get("kind") == "launchd" and _legacy_label(entry.get("label")):
            if entry.get("retired") or _remove(entry):
                _forget(entry)
                removed.append(entry["path"])
            else:
                raise errors.refused("a legacy service definition was edited; resolve it before reinstalling",
                                     "requirement_missing", details={"path": entry["path"]})
    agents = Path.home() / "Library/LaunchAgents"
    for prefix in platform.LEGACY_BUNDLE_PREFIXES:
        for path in sorted(agents.glob(f"{prefix}.*.plist")) if agents.is_dir() else []:
            if path.is_symlink() or not path.is_file():
                continue
            try:
                label = plistlib.loads(path.read_bytes()).get("Label")
            except (OSError, ValueError, plistlib.InvalidFileException):
                continue
            if not _legacy_label(label):
                continue
            _require_service_access()
            util.run(["launchctl", "bootout", f"gui/{os.getuid()}/{label}"], timeout=10)
            path.unlink(missing_ok=True)
            removed.append(str(path))
    store.update_json(paths.install_file(), lambda d: {**d, "label_migration_pending": False})
    return list(dict.fromkeys(removed))


def uninstall() -> list[str]:
    removed = []
    with store.locked(store.lock_path(paths.install_file())):
        entries = [r for r in _records() if r.get("purpose") == "scheduler"]
        for entry in entries:
            if _remove(entry):
                removed.append(entry["path"])
        if any(r["kind"] == "systemd" for r in entries):
            _run(["systemctl", "--user", "daemon-reload"])
    return list(dict.fromkeys(removed))


def status() -> dict:
    records = [r for r in _records() if r.get("purpose") == "scheduler"]
    entries = []
    for r in records:
        if r["kind"] == "cron":
            if any(line.endswith(r["label"]) for line in _cron_lines()):
                entries.extend(r.get("entries", []))
        elif Path(r["path"]).is_file() and (r["kind"] != "systemd" or r["path"].endswith(".timer")):
            entries.append({k: r[k] for k in ("period", "argv", "path")})
    return {"backend": records[0]["kind"] if records else backend(), "installed": bool(entries), "entries": entries}
