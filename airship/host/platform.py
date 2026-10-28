"""OS facts: metrics, memory and disk, PATH for non-login shells, login shell, Python check."""

from __future__ import annotations

import os
import platform as _stdlib_platform
import plistlib
import pwd
import re
import shutil
import sys
import tempfile
from pathlib import Path
from xml.parsers.expat import ExpatError

from .. import paths, util
from ..model import Check


# Process names that are a shell (a `-` prefix marks a login shell); add `login_shell()`'s name.
SHELLS = ("zsh", "-zsh", "bash", "-bash", "sh", "-sh", "dash", "-dash", "fish", "-fish",
          "ksh", "-ksh", "tcsh", "-tcsh", "csh", "-csh", "login")

# Tool prefixes a non-login ssh session lacks (Homebrew on both architectures, user bins).
COMMON_PREFIXES = ("/opt/homebrew/bin", "/opt/homebrew/sbin", "/usr/local/bin", "/usr/local/sbin",
                   "~/.local/bin", "~/bin")
SYSTEM_PATH = ("/usr/bin", "/bin", "/usr/sbin", "/sbin")

MIN_PYTHON = (3, 12)

# Reverse-DNS prefix of every identifier airship registers with the OS (LaunchAgent labels, the
# app bundle id). The app's own bundle id is `<BUNDLE_PREFIX>.app`.
BUNDLE_PREFIX = "party.airship"
# Label prefixes written by earlier builds; `scheduler.migrate_labels` retires them.
LEGACY_BUNDLE_PREFIXES = (".".join(("dev", "agentairship")),)

_chip: str | None = None


def os_name() -> str:
    """`macos` | `linux` | other platform name."""
    if sys.platform == "darwin":
        return "macos"
    if sys.platform.startswith("linux"):
        return "linux"
    return sys.platform


def _power_probe(argv: list[str]) -> str | None:
    try:
        proc = util.run(argv, timeout=5)
        return proc.out if proc.ok else None
    except (OSError, UnicodeError):
        return None


def power_status(*, login: bool = False) -> dict:
    """Read macOS always-on facts; {} elsewhere. None means unreadable.

    settings contains sleep/autorestart/womp integers (None for malformed values);
    absent keys were not reported by pmset. login compares autoLoginUser to this uid.
    Probes never change settings or ask for privileges.
    """
    if os_name() != "macos":
        return {}
    battery = _power_probe(["pmset", "-g", "batt"])
    portable = None
    if battery:
        if "InternalBattery" in battery:
            portable = True
        elif re.search(r"^Now drawing from 'AC Power'\s*$", battery, re.M):
            portable = False
    output = _power_probe(["pmset", "-g"])
    settings = {}
    for line in (output or "").splitlines():
        match = re.match(r"^\s+(sleep|autorestart|womp)\s+(\S+)(?:\s.*)?$", line)
        if match:
            key, value = match.groups()
            settings[key] = int(value) if value.isascii() and value.isdecimal() else None
    vault = _power_probe(["fdesetup", "status"])
    match = re.search(r"^FileVault is (On|Off)\.\s*$", vault or "", re.M)
    facts = {"battery": portable, "settings": settings or None,
             "filevault": match.group(1) == "On" if match else None}
    if login:
        output = _power_probe(["defaults", "export", "/Library/Preferences/com.apple.loginwindow", "-"])
        automatic = None
        if output is not None:
            try:
                prefs = plistlib.loads(output.encode())
                if isinstance(prefs, dict):
                    user = prefs.get("autoLoginUser", "")
                    if isinstance(user, str):
                        automatic = user == pwd.getpwuid(os.getuid()).pw_name
            except (ValueError, plistlib.InvalidFileException, ExpatError, KeyError, OSError):
                pass
        facts["login"] = automatic
    return facts


def _extra_path(cfg) -> list[str]:
    raw = getattr(cfg, "raw", cfg)
    if not isinstance(raw, dict):
        return []
    self_id = raw.get("self") or getattr(cfg, "self_id", None)
    host = (raw.get("hosts") or {}).get(self_id) if self_id else None
    extra = (host or {}).get("extra_path") or raw.get("extra_path") or []
    return [str(p) for p in extra if isinstance(p, str) and p]


def setup_env(cfg=None) -> None:
    """Prepend common tool prefixes and config `extra_path` to PATH before any subprocess runs."""
    os.environ["PATH"] = base_path(_extra_path(cfg))


def base_path(extra: list[str] | tuple[str, ...] = ()) -> str:
    """The PATH value setup_env would install."""
    entries = [*extra, *COMMON_PREFIXES, str(paths.home() / "bin"), *SYSTEM_PATH,
               *os.environ.get("PATH", "").split(os.pathsep)]
    out: list[str] = []
    for e in entries:
        e = os.path.expanduser(e) if e else ""
        if e and e not in out:
            out.append(e)
    return os.pathsep.join(out)


# ---------------------------------------------------------------------------------------------
# Metrics


def _sysctl(name: str) -> str:
    p = util.run(["sysctl", "-n", name], timeout=5)
    return p.out.strip() if p.ok else ""


def _meminfo() -> dict[str, int]:
    out: dict[str, int] = {}
    try:
        with open("/proc/meminfo") as fh:
            for line in fh:
                k, _, v = line.partition(":")
                f = v.split()
                if f and f[0].isdigit():
                    out[k.strip()] = int(f[0]) * 1024
    except OSError:
        pass
    return out


def _mem_bytes() -> int | None:
    if os_name() == "macos":
        v = _sysctl("hw.memsize")
        return int(v) if v.isdigit() else None
    return _meminfo().get("MemTotal")


def _chip_name() -> str:
    global _chip
    if _chip is None:
        chip = ""
        if os_name() == "macos":
            chip = _sysctl("machdep.cpu.brand_string")
        else:
            try:
                with open("/proc/cpuinfo") as fh:
                    for line in fh:
                        k, _, v = line.partition(":")
                        if k.strip() in ("model name", "Hardware", "Model") and v.strip():
                            chip = v.strip()
                            break
            except OSError:
                pass
        _chip = chip or _stdlib_platform.machine()
    return _chip


def metrics() -> dict:
    """{cpus, load1, mem_gb, mem_free_pct, disk_free_gb, chip}."""
    try:
        load1 = round(os.getloadavg()[0], 2)
    except OSError:
        load1 = None
    mem = _mem_bytes()
    free = mem_free_pct()
    return {"cpus": os.cpu_count(), "load1": load1,
            "mem_gb": round(mem / 2 ** 30) if mem else None,
            "mem_free_pct": round(free) if free is not None else None,
            "disk_free_gb": disk_free_gb(str(paths.home())), "chip": _chip_name()}


def mem_free_pct() -> float | None:
    """Free (available) memory as a percentage."""
    if os_name() == "macos":
        p = util.run(["memory_pressure"], timeout=10)
        m = re.search(r"free percentage:\s*(\d+(?:\.\d+)?)%", p.out or "")
        return float(m.group(1)) if m else None
    info = _meminfo()
    total, avail = info.get("MemTotal"), info.get("MemAvailable")
    if not total or avail is None:
        return None
    return round(avail * 100.0 / total, 1)


def _existing(path: str) -> Path:
    p = Path(path).expanduser()
    p = p if p.is_absolute() else Path.cwd() / p
    while not p.exists() and p != p.parent:
        p = p.parent
    return p


def disk_free_gb(path: str) -> float | None:
    """Free disk space on the filesystem holding `path`."""
    try:
        return round(shutil.disk_usage(_existing(path)).free / 1e9, 1)
    except OSError:
        return None


def case_insensitive(path: str) -> bool:
    """True when the filesystem at `path` is case-insensitive."""
    d = _existing(path)
    if not d.is_dir():
        d = d.parent
    try:
        fd, probe = tempfile.mkstemp(prefix="airship-case-", dir=d)
    except OSError:
        probe = None
    if probe is not None:
        os.close(fd)
        try:
            return os.path.exists(os.path.join(d, os.path.basename(probe).upper()))
        finally:
            os.unlink(probe)
    for part in (d, *d.parents):   # read-only dir: compare an existing name with letters
        name = part.name
        if name and name.swapcase() != name:
            other = part.with_name(name.swapcase())
            try:
                return other.exists() and os.path.samefile(part, other)
            except OSError:
                return False
    return False


# ---------------------------------------------------------------------------------------------
# Shells and Python


def login_shell() -> str:
    """The user's login shell path."""
    try:
        shell = pwd.getpwuid(os.getuid()).pw_shell
    except KeyError:
        shell = ""
    shell = shell or os.environ.get("SHELL", "")
    return shell if shell and os.path.isabs(shell) else "/bin/sh"


def shell_command(cmd: str, login: bool = True) -> list[str]:
    """argv that runs `cmd` in the user's (login) shell."""
    shell = login_shell()
    if login and os.path.basename(shell) not in ("csh", "tcsh"):   # csh takes -l only alone
        return [shell, "-l", "-c", cmd]
    return [shell, "-c", cmd]


def python_status() -> Check:
    """Whether this interpreter is ≥ 3.12 and usable for the wrapper."""
    exe = sys.executable or ""
    ver = ".".join(map(str, sys.version_info[:3]))
    want = ".".join(map(str, MIN_PYTHON))
    if sys.version_info < MIN_PYTHON:
        return Check(id="python.version", level="fail", title=f"Python {ver} is older than {want}",
                     area="host", detail=exe,
                     remedy=f"install Python {want} or newer and re-run the installer with it")
    if not exe or not os.path.isabs(exe) or not os.access(exe, os.X_OK):
        return Check(id="python.path", level="fail", title="Interpreter path is not usable",
                     area="host", detail=exe or "sys.executable is empty",
                     remedy="run airship with an absolute Python path")
    return Check(id="python", level="pass", title=f"Python {ver}", area="host", detail=exe)
