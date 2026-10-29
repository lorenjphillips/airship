"""Every path under AIRSHIP_HOME (00-architecture.md §5). No other module builds one.

`home()` reads `AIRSHIP_HOME` on every call, so tests can point it at a temp dir.
"""

from __future__ import annotations

import os
import re
import sys
from pathlib import Path

from . import errors
from .model import DECISION_ID_RE, HISTORY_ID_RE, MOVE_ID_RE, UNIT_NAME_RE

HOME_MODE = 0o700

# Subdirectories created by ensure_layout().
LAYOUT_DIRS: tuple[str, ...] = (
    "run", "bin", "lib", "lib/frameworks", "frameworks", "frameworks/.synced",
    "state", "state/framework", "state/plugins", "state/sign-in", "units", "decisions", "history", "transcripts",
    "moves", "moves/retained", "repos", "worktrees", "workspaces", "uploads", "jobs", "logs",
)


def home() -> Path:
    """The state root: `$AIRSHIP_HOME`, else `~/.airship`. Always absolute."""
    raw = os.environ.get("AIRSHIP_HOME")
    p = Path(raw).expanduser() if raw else Path.home() / ".airship"
    return p if p.is_absolute() else Path.cwd() / p


def _check(name: str, regex, what: str, code: str = "invalid_name") -> str:
    if not isinstance(name, str) or not regex.fullmatch(name):
        raise errors.usage(f"invalid {what}: {name!r}", code)
    return name


def default_cwd() -> str:
    """The folder a unit starts in when none is given: this process's cwd, unless that is `/`, which is
    what apps and service managers launch with and never a project, in which case the user's home."""
    cwd = os.getcwd()
    return str(Path.home()) if cwd == os.sep else cwd


def config_file() -> Path:
    return home() / "config.json"


def host_file() -> Path:
    return home() / "host.json"


def install_file() -> Path:
    return home() / "install.json"


def run_dir() -> Path:
    return home() / "run"


def mobile_token_file() -> Path:
    """Operator-owned bearer credential for the optional foreground mobile bridge."""
    return home() / "mobile.token"


def state_dir() -> Path:
    return home() / "state"


def search_index() -> Path:
    return state_dir() / "search.sqlite3"


def transcript_refs() -> Path:
    return home() / "transcripts"


def command_cache(key: str) -> Path:
    if not re.fullmatch(r"[a-f0-9]{24}", key):
        raise errors.usage("invalid command cache key", "invalid_value")
    return state_dir() / "commands" / (key + ".json")


def sign_in_file(runtime: str) -> Path:
    return state_dir() / "sign-in" / f"{_check(runtime, UNIT_NAME_RE, 'runtime')}.json"


def sign_in_pipe(runtime: str, attempt: str) -> Path:
    return run_dir() / f"sign-in-{_check(runtime, UNIT_NAME_RE, 'runtime')}-{_check(attempt, UNIT_NAME_RE, 'attempt')}.pipe"


def start_counter() -> Path:
    """Sequences for unnamed starts, including repeated framework names."""
    return state_dir() / "start-counter.json"


def unit_state(name: str) -> Path:
    return state_dir() / f"{_check(name, UNIT_NAME_RE, 'unit name')}.json"


def unit_dir(name: str) -> Path:
    return home() / "units" / _check(name, UNIT_NAME_RE, "unit name")


def decisions_dir() -> Path:
    return home() / "decisions"


def decision_file(decision_id: str) -> Path:
    return decisions_dir() / f"{_check(decision_id, DECISION_ID_RE, 'decision id', 'bad_args')}.json"


def history_dir() -> Path:
    return home() / "history"


def history_file(history_id: str) -> Path:
    return history_dir() / f"{_check(history_id, HISTORY_ID_RE, 'history id', 'bad_args')}.json"


def moves_dir() -> Path:
    return home() / "moves"


def move_file(move_id: str, suffix: str) -> Path:
    """`moves/<id><suffix>`, e.g. suffix `.src.json`, `.lock`, `.events.jsonl`, `` (bundle dir)."""
    _check(move_id, MOVE_ID_RE, "move id", "bad_args")
    if "/" in suffix or ".." in suffix:
        raise errors.usage(f"invalid move file suffix: {suffix!r}")
    return moves_dir() / f"{move_id}{suffix}"


def logs_dir() -> Path:
    return home() / "logs"


def log_file(name: str = "airship.log") -> Path:
    if "/" in name or name.startswith("."):
        raise errors.usage(f"invalid log name: {name!r}")
    return logs_dir() / name


def frameworks_dir() -> Path:
    """User frameworks (`framework new`, `framework eject`)."""
    return home() / "frameworks"


def synced_frameworks_dir() -> Path:
    return frameworks_dir() / ".synced"


def builtin_frameworks_dir() -> Path:
    """Built-in frameworks extracted from the zipapp; core-managed."""
    return home() / "lib" / "frameworks"


def worktrees_dir() -> Path:
    return home() / "worktrees"


def workspaces_dir() -> Path:
    return home() / "workspaces"


def uploads_dir() -> Path:
    """Files copied here by `airship upload` (one `<UTC stamp>-<hex>/` dir per upload)."""
    return home() / "uploads"


def mirrors_dir() -> Path:
    return home() / "repos"


def repos_index() -> Path:
    return home() / "repos.json"


def events_file() -> Path:
    return home() / "events.jsonl"


def audit_file() -> Path:
    return home() / "audit.jsonl"


def bin_wrapper() -> Path:
    return home() / "bin" / "airship"


def zipapp() -> Path:
    return home() / "lib" / "airship.pyz"


def running_zipapp() -> Path | None:
    """The .pyz this process runs from, or None when running from a source tree."""
    pkg = Path(__file__).resolve().parent
    for parent in (pkg, *pkg.parents):
        if parent.suffix == ".pyz" and parent.is_file():
            return parent
    return None


def self_argv() -> list[str]:
    """argv that re-invokes this same airship (detached helpers, hooks, launchers)."""
    pyz = running_zipapp()
    if pyz is not None:
        return [sys.executable, str(pyz)]
    return [sys.executable, str(Path(__file__).resolve().parent / "__main__.py")]


def ensure_layout() -> Path:
    """Create AIRSHIP_HOME (mode 0700) and its subdirectories. Idempotent."""
    root = home()
    root.mkdir(parents=True, exist_ok=True)
    try:
        os.chmod(root, HOME_MODE)
    except OSError:
        pass
    for d in LAYOUT_DIRS:
        (root / d).mkdir(parents=True, exist_ok=True)
    return root


def usage_fixture() -> Path:
    return state_dir() / "stub-usage.json"


def secrets_dir() -> Path:
    return home() / "secrets"


def provider_secret(provider: str) -> Path:
    if not isinstance(provider, str) or not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,31}", provider):
        raise errors.usage("invalid provider id", "invalid_provider")
    return secrets_dir() / (provider + ".key")


def provider_models() -> Path:
    return state_dir() / "provider-models.json"
