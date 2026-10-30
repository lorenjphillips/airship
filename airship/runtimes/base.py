"""The runtime adapter contract (runtimes.md §2).

Everything that differs between agent CLIs is a `Runtime` method or a `RuntimeCaps` flag; core
never branches on a runtime name. `LaunchSpec`, `LaunchPlan`, `Observation` and `Blocked` are
defined in `airship.model` (shared with core) and re-exported here.
"""

from __future__ import annotations

import contextlib
import json
import math
import os
import re
import shlex
import shutil
from datetime import datetime, timezone
from pathlib import Path

from .. import errors, paths, store, util
from ..host import procs
from . import screen

from dataclasses import dataclass, field
from typing import TYPE_CHECKING, Protocol, runtime_checkable

from ..model import (Blocked, JsonMixin, LaunchPlan, LaunchSpec, Observation, PaneView,  # noqa: F401
                     Unit)

if TYPE_CHECKING:  # L1 type only; adapters receive a Server instance from core
    from ..host.tmux import Server

__all__ = [
    "RuntimeCaps", "ToolCheck", "ModelInfo", "LaunchSpec", "LaunchPlan", "Observation", "Blocked",
    "SessionRef", "ExecEvent", "Unsupported", "Runtime", "REFRESH_MODES", "CARRY_STRATEGIES",
    "BLOCKING_SCREEN_KINDS",
]

REFRESH_MODES = ("handoff", "compact")
CARRY_STRATEGIES = ("resume", "handoff", "fresh")
BLOCKING_SCREEN_KINDS = ("login", "trust", "picker", "permission")


def _trust_root(cwd: str) -> str:
    """Resolve native folder trust for a checkout, including linked worktrees.

    Native trust follows .git/worktrees/<id> back to the main checkout, rather
    than trusting the linked checkout's top level. Do not follow an unrelated
    gitdir pointer: both administrative links must agree with this checkout.
    """
    directory = Path(os.path.realpath(cwd))
    try:
        for root in (directory, *directory.parents):
            marker = root / ".git"
            if marker.is_symlink():
                return str(directory)
            if marker.is_dir() and (marker / "HEAD").is_file():
                return str(root)
            if not marker.is_file():
                continue
            pointer = marker.read_text().strip()
            if not pointer.startswith("gitdir:"):
                return str(directory)
            gitdir = (root / pointer[7:].strip()).resolve()
            common = (gitdir / (gitdir / "commondir").read_text().strip()).resolve()
            backlink = (gitdir / (gitdir / "gitdir").read_text().strip()).resolve()
            if (gitdir.parent == common / "worktrees" and backlink == marker
                    and common.name == ".git" and (common / "HEAD").is_file()):
                return str(common.parent)
            return str(directory)
    except (OSError, ValueError, RuntimeError):
        pass
    return str(directory)


@dataclass(slots=True, frozen=True)
class RuntimeCaps(JsonMixin):
    hooks: bool                  # native hooks drive state
    session_id_at_launch: bool   # the session id is chosen by airship
    refresh_mode: str            # "handoff" | "compact"
    exec_mode: bool              # headless one-shot supported
    idle_resume: bool            # resume with no prompt, idle at the input box
    roster_source: str           # "native" | "merged"
    custom_providers: bool = False
    provider_wire_apis: tuple[str, ...] = ("responses",)
    interrupt: bool = False
    file_references: bool = False
    image_references: bool = False


@dataclass(slots=True)
class ToolCheck(JsonMixin):
    installed: bool
    path: str | None = None
    version: str | None = None
    min_version: str = ""
    logged_in: bool | None = None
    remedy: str | None = None


@dataclass(slots=True)
class ModelInfo(JsonMixin):
    id: str
    label: str = ""
    window: int | None = None
    max_window: int | None = None
    compact_pct: float | None = None
    efforts: list[str] = field(default_factory=list)
    default_effort: str | None = None
    hidden: bool = False
    priority: int | None = None
    sources: list[str] = field(default_factory=list)
    provider: str | None = None
    provider_name: str | None = None
    window_source: str = "assumed"   # roster | config | id | assumed; sessions also observed | unknown


@dataclass(slots=True)
class SessionRef(JsonMixin):
    id: str | None
    files: list[str] = field(default_factory=list)
    bytes: int = 0
    open_by: list[int] = field(default_factory=list)
    runtime_version: str | None = None
    warnings: list[str] = field(default_factory=list)


@dataclass(slots=True)
class ExecEvent(JsonMixin):
    """One parsed line of a headless run's JSONL output."""
    session_id: str | None
    kind: str                    # session|message|tool|denied|tokens|done|error
    text: str = ""
    tokens: int | None = None


class Unsupported(Exception):
    """The only exception the protocol defines: this runtime can't do what was asked
    (e.g. a permission mode its CLI version lacks). Everything else raises AirshipError."""

    def __init__(self, reason: str) -> None:
        super().__init__(reason)
        self.reason = reason


@runtime_checkable
class Runtime(Protocol):
    name: str
    caps: RuntimeCaps
    min_version: str
    blocking_screens: dict[str, list[re.Pattern]]

    # discovery and tools
    def check(self, *, fresh: bool = False) -> ToolCheck: ...
    def sign_in_status(self) -> bool | None: ...
    def sign_in_plan(self) -> dict: ...
    def sign_in_update(self, output: str) -> dict: ...
    def sign_in_input(self, code: str) -> str: ...
    def detect(self, args: str) -> bool: ...
    def probe(self) -> dict[str, bool]: ...
    def roster(self, *, refresh: bool = False) -> list[ModelInfo]: ...
    def commands(self, cwd: str, *, refresh: bool = False) -> dict: ...
    def context_window(self, model: str | None) -> int | None: ...
    def observed_window(self, state: dict) -> int | None: ...
    def efforts(self, model: str | None) -> list[str]: ...

    def usage(self, sessions: list[dict]) -> dict: ...

    # launch
    def permission_argv(self, mode: str, unit_mode: str) -> list[str]: ...
    def launch(self, spec: LaunchSpec) -> LaunchPlan: ...
    def resume(self, spec: LaunchSpec) -> LaunchPlan: ...
    def parse_exec_line(self, line: str) -> ExecEvent | None: ...

    # sessions
    def session_id(self, pv: PaneView, state: dict) -> str | None: ...
    def transcript(self, session_id: str, cwd: str) -> str | None: ...

    def transcript_source(self, state: dict, cache: dict): ...
    def transcript_parser(self, session_id: str): ...

    # hooks
    def statusline(self, payload: bytes, *, unit: str | None, launch_id: str | None, command: str | None) -> util.Proc: ...
    def hook_settings(self, spec: LaunchSpec, hook_cmd: list[str]) -> dict | None: ...
    def normalize_hook(self, event: str, payload: dict) -> tuple[str, dict]: ...
    def hook_response(self, event: str, result: dict | None) -> dict | None: ...

    # activity, gate, context
    def observe(self, pv: PaneView, state: dict, cache: dict) -> Observation: ...
    def blocked(self, pv: PaneView, state: dict) -> Blocked | None: ...
    def dialog_key(self, pv: PaneView, choice: int) -> str | None: ...
    def idle_reason(self, obs: Observation, pv: PaneView) -> str: ...
    def ready_for_input(self, pv: PaneView, state: dict, obs: Observation) -> str: ...
    def ctx_tokens(self, transcript: str | None) -> int | None: ...

    # refresh and delivery
    def refresh_text(self, request: str) -> str: ...
    def clear_text(self) -> str: ...
    def send(self, server: "Server", pane: str, text: str) -> None: ...
    def attachment_text(self, text: str, attachments: list[dict]) -> str: ...
    def submitted(self, server: "Server", pane: str, state: dict, t0: float) -> bool: ...
    def interrupt(self, server: "Server", pane: str) -> None: ...

    # moves and adopt
    def session_ref(self, unit: Unit, pv: PaneView | None) -> SessionRef: ...
    def session_quiescent(self, ref: SessionRef) -> str: ...
    def export_session(self, ref: SessionRef, out_dir: str) -> dict: ...
    def import_session(self, blob: dict, bundle_dir: str, dest_cwd: str) -> list[dict]: ...
    def carry_strategy(self, ref: SessionRef, dest_facts: dict) -> tuple[str, str]: ...
    def verify_resumed(self, pv: PaneView, session_id: str, t0: float, size0: int) -> str: ...
    def verify_session_files(self, blob: dict, dest_cwd: str) -> str: ...
    def last_step(self, transcript: str | None) -> str: ...
    def parse_observed(self, argv: list[str]) -> dict: ...


# Every protocol member, for contract tests and the stub adapters.
PROTOCOL_METHODS: tuple[str, ...] = (
    "statusline", "usage", "check", "sign_in_status", "sign_in_plan", "sign_in_update", "sign_in_input",
    "detect", "probe", "roster", "commands", "context_window", "observed_window", "efforts", "permission_argv",
    "launch", "resume", "parse_exec_line", "session_id", "transcript", "hook_settings",
    "transcript_source", "transcript_parser", "normalize_hook", "hook_response", "observe", "blocked", "dialog_key", "idle_reason", "ready_for_input",
    "ctx_tokens", "refresh_text", "clear_text", "send", "attachment_text", "submitted", "interrupt", "session_ref",
    "session_quiescent", "export_session", "import_session", "carry_strategy", "verify_resumed",
    "verify_session_files", "last_step", "parse_observed",
)
PROTOCOL_ATTRS: tuple[str, ...] = ("name", "caps", "min_version", "blocking_screens")


def _json(path, default=None):
    try:
        value = store.read_json(path, default)
        return default if isinstance(default, dict) and not isinstance(value, dict) else value
    except (OSError, ValueError, TypeError):
        return default


def _tail(path):
    if not path or str(path).endswith(".zst"):
        return []
    try:
        with open(path, "rb") as f:
            f.seek(0, 2)
            f.seek(max(0, f.tell() - 512 * 1024))
            lines = f.read().decode("utf-8", "replace").splitlines()
    except (OSError, TypeError):
        return []
    out = []
    for line in lines:
        try:
            d = json.loads(line)
            if not isinstance(d, dict):
                continue
            if "payload" in d and not isinstance(d["payload"], dict):
                continue
            if "message" in d and not isinstance(d["message"], dict):
                continue
            out.append(d)
        except ValueError:
            continue
    return out


def _timestamp(value):
    if isinstance(value, str) and re.fullmatch(r"[0-9]+(?:\.[0-9]+)?", value):
        value = float(value)
    if type(value) in (int, float):
        try:
            return (value / 1000 if value > 10**11 else value) if math.isfinite(value) else None
        except OverflowError:
            return None
    if not isinstance(value, str):
        return None
    try:
        stamp = datetime.fromisoformat(value.replace("Z", "+00:00"))
        return stamp.replace(tzinfo=timezone.utc).timestamp() if stamp.tzinfo is None else stamp.timestamp()
    except (TypeError, ValueError, OverflowError, OSError):
        return None


def _epoch(value):
    timestamp = _timestamp(value)
    return int(timestamp) if timestamp is not None else None


def _detect(name, args):
    try:
        argv = shlex.split(args)
    except ValueError:
        return False
    if not argv:
        return False
    first = Path(argv[0]).name
    if first in ("sh", "bash", "zsh", "fish", "dash", "ksh"):
        # A shell wrapper is evidence only when its command invokes the runtime,
        # never when the name occurs in an echo, comment or transcript argument.
        for i, arg in enumerate(argv[1:], 1):
            if arg.startswith("-") and "c" in arg[1:] and i + 1 < len(argv):
                try:
                    command = shlex.split(argv[i + 1])
                except ValueError:
                    return False
                if command[:1] == ["exec"]:
                    command = command[1:]
                return bool(command) and Path(command[0]).name not in ("sh", "bash", "zsh", "fish", "dash", "ksh") and _detect(name, shlex.join(command))
        return False
    return first == name or (len(argv) > 1 and
                             (first in ("node", "nodejs", "bun") or first.lower().startswith("python")) and
                             Path(argv[1]).name in (name, name + ".js", name + ".py"))


def _runtime_procs(rt, pv):
    return [p for p in pv.procs if rt.detect(p.get("args") or shlex.join(p.get("argv") or []))]


def _help(name, extra=()):
    try:
        p = util.run([name, *extra, "--help"], timeout=5)
        return p.out if p.ok else ""
    except OSError:
        return ""


def _check(rt, fresh=False):
    file = paths.state_dir() / "tools.json"
    hit = (_json(file, {}) or {}).get(rt.name, {})
    hit = hit if isinstance(hit, dict) else {}
    if not fresh and type(hit.get("at")) in (int, float) and util.now() - hit["at"] < 600 and isinstance(hit.get("check"), dict):
        return ToolCheck.from_json(hit["check"])
    executable = shutil.which(rt.name)
    version = None
    if executable:
        p = util.run([executable, "--version"], timeout=5)
        if not p.ok:
            executable = None
        m = re.search(r"\d+(?:\.\d+)+", p.out)
        version = m[0] if m else None
    logged = rt.sign_in_status() if executable else None
    remedy = "airship runtimes sign-in " + rt.name
    if not executable:
        remedy = "install " + rt.name
    elif version and _version(version) < _version(rt.min_version):
        remedy = "upgrade " + rt.name + " to " + rt.min_version
    result = ToolCheck(bool(executable), executable, version, rt.min_version, logged,
                       remedy if not executable or logged is not True or (version and _version(version) < _version(rt.min_version)) else None)
    store.update_json(file, lambda d: d.update({rt.name: {"at": util.now(), "check": result.to_json()}}))
    return result


def _version(value):
    return tuple(int(x) for x in re.findall(r"\d+", value or "0"))


def _blocked(kind, text, opts=(), source="screen", since=None):
    import hashlib
    opts = list(opts)
    digest = hashlib.sha1((kind + "\0" + text + "\0" + "\0".join(opts)).encode()).hexdigest()
    return Blocked(kind, text, opts, digest, since or util.now(), source)


def _screen(pv):
    return pv.screen(escapes=True) if pv.capture is not None or True in pv._screens else pv.screen()


def _gate(rt, obs, pv):
    if pv.row.pane_dead or not _runtime_procs(rt, pv):
        return "not running"
    if obs.blocked:
        return "dialog open"
    if obs.activity == "starting":
        return "starting"
    if obs.turn_active or obs.activity in ("working", "unknown"):
        return "busy"
    return ""


def _ready(rt, pv, state, obs):
    if pv.row.pane_dead or not _runtime_procs(rt, pv):
        return "not running"
    if state.get("move") or state.get("move_id") or pv.row.tags.get("move"):
        return "moving"
    if state.get("phase"):
        return "refreshing"
    return _gate(rt, obs, pv) or ("draft in input" if obs.draft else "")


def _send(rt, server, pane, text, delay):
    t0 = util.now_f()
    row = _pane(server, pane)
    state = _pane_state(row, pane)
    server.send_text(pane, text, paste=True, enter=False)
    util.sleep(delay)
    server.send_key(pane, "Enter")
    end = util.monotonic() + 5
    while util.monotonic() < end:
        if rt.submitted(server, pane, state, t0):
            return
        util.sleep(0.2)
    raise errors.not_ready("input was not submitted: " + screen.last_line(server.capture(pane)), "not_submitted")


def _interrupt(rt, server, pane):
    server.send_key(pane, "Escape")
    util.sleep(4)
    row = _pane(server, pane)
    if row is None or row.pane_dead:
        return
    from ..model import PaneView
    pv = PaneView(row, procs.proc_tree(row.pane_pid or 0, procs.proc_table()), server.capture)
    state = _pane_state(row, pane)
    obs = rt.observe(pv, state, {})
    if obs.turn_active or obs.activity == "working":
        raise errors.not_ready("runtime is still busy after interrupt", "busy")


def _holders(files, writable=True):
    # A reader (a transcript follower, an editor, tail -f) never drives a session; only writers count.
    if not files:
        return []
    pids = [p["pid"] for p in procs.proc_table()]
    wanted = {os.path.realpath(f) for f in files}
    return [pid for pid, names in procs.open_files(pids, writable=writable).items()
            if any(os.path.realpath(n) in wanted for n in names)]


def _stable(files):
    def stat():
        return [(str(f), Path(f).stat().st_size, Path(f).stat().st_mtime_ns) for f in files]
    try:
        before = stat()
        util.sleep(2)
        return "" if before == stat() else "session files are changing"
    except OSError:
        return "session file is unreadable"


def _export(rt, ref, out_dir, root):
    entries = []
    root = Path(root).resolve()
    for source in ref.files:
        p = Path(source)
        if p.is_symlink():
            raise errors.refused("session symlink cannot be exported", "preflight_failed")
        try:
            rel = p.resolve().relative_to(root)
            data = p.read_bytes()
            store.write_bytes(Path(out_dir) / rel, data)
        except ValueError as exc:
            raise errors.refused("session path escapes its root", "preflight_failed") from exc
        except OSError as exc:
            raise errors.internal("cannot export session file: " + str(exc)) from exc
        entries.append({"path": rel.as_posix(), "bytes": len(data)})
    return {"runtime": rt.name, "id": ref.id, "files": entries}


def _relative(entry):
    raw = entry.get("path") if isinstance(entry, dict) else entry
    if not isinstance(raw, str) or "\0" in raw:
        raise errors.refused("invalid session bundle path", "preflight_failed")
    p = Path(raw)
    if p.is_absolute() or ".." in p.parts or not p.parts:
        raise errors.refused("unsafe session bundle path", "preflight_failed")
    return p


def _copy_import(source, target):
    if source.is_symlink() or not source.is_file():
        raise errors.refused("invalid session bundle file", "preflight_failed")
    data = source.read_bytes()
    if target.is_symlink():
        raise errors.refused("destination session file is a symlink", "preflight_failed")
    if target.exists():
        if not target.is_file() or target.read_bytes() != data:
            raise errors.refused("destination session file conflicts: " + str(target), "preflight_failed")
        return []
    store.write_bytes(target, data)
    record = {"kind": "file", "path": str(target), "digest": util.path_digest(target)}
    def journal(doc):
        entry = {**record, "kind": "session_transcript", "written_at": util.now()}
        if not any(r.get("path") == str(target) for r in doc.setdefault("outside", [])):
            doc["outside"].append(entry)
    if not target.resolve().is_relative_to(paths.home().resolve()):
        try:
            store.update_json(paths.install_file(), journal)
        except OSError:
            if util.path_digest(target) == record["digest"]:
                target.unlink(missing_ok=True)
            raise
    return [record]


def _roster_cached(name, refresh, load):
    path = paths.state_dir() / "roster.json"
    hit = (_json(path, {}) or {}).get(name, {})
    hit = hit if isinstance(hit, dict) else {}
    saved = hit.get("models")
    valid = isinstance(saved, list) and all(isinstance(m, dict) and isinstance(m.get("id"), str) for m in saved)
    if not refresh and valid and type(hit.get("at")) in (int, float) and util.now() - hit["at"] < 600:
        return [ModelInfo.from_json(m) for m in saved]
    models = load()
    store.update_json(path, lambda d: d.update({name: {"at": util.now(), "models": [m.to_json() for m in models]}}))
    return models


def _recent(pv, state):
    at = _epoch(state.get("window_activity") or pv.row.tags.get("window_activity") or state.get("activity_at"))
    return at is not None and util.now_f() - at < 20


def _import_pairs(pairs, bundle_dir, root):
    bundle, root = Path(bundle_dir).resolve(), Path(root).resolve()
    created = []
    try:
        for source, target in pairs:
            if not source.resolve().is_relative_to(bundle) or not target.resolve().is_relative_to(root):
                raise errors.refused("session path escapes its root", "preflight_failed")
            if target.is_symlink():
                raise errors.refused("destination session file is a symlink", "preflight_failed")
        # Lock the entire batch so concurrent imports cannot reuse a file we later roll back.
        with contextlib.ExitStack() as locks:
            for target in sorted({target for _, target in pairs}):
                locks.enter_context(store.locked(store.lock_path(target)))
            mapped = {}
            for source, target in pairs:
                if not source.resolve().is_relative_to(bundle) or not target.resolve().is_relative_to(root):
                    raise errors.refused("session path escapes its root", "preflight_failed")
                if source.is_symlink() or not source.is_file() or target.is_symlink():
                    raise errors.refused("invalid session bundle file", "preflight_failed")
                data = source.read_bytes()
                if target in mapped and mapped[target] != data:
                    raise errors.refused("session files map to the same destination", "preflight_failed")
                mapped[target] = data
                if target.exists() and (not target.is_file() or target.read_bytes() != data):
                    raise errors.refused("destination session file conflicts: " + str(target), "preflight_failed")
            try:
                for source, target in pairs:
                    created.extend(_copy_import(source, target))
            except (OSError, errors.AirshipError):
                for entry in reversed(created):
                    target = Path(entry["path"])
                    if util.path_digest(target) == entry["digest"]:
                        target.unlink(missing_ok=True)
                raise
    except (OSError, errors.AirshipError) as exc:
        if isinstance(exc, errors.AirshipError):
            raise
        raise errors.internal("cannot import session files: " + str(exc)) from exc
    return created


def _verified_files(blob, mapped):
    try:
        for entry, target in mapped:
            if not target.is_file() or target.is_symlink():
                return "session file missing: " + str(target)
            if isinstance(entry, dict) and entry.get("bytes") is not None and target.stat().st_size != entry["bytes"]:
                return "session file size differs: " + str(target)
    except (OSError, ValueError, errors.AirshipError):
        return "session file is unreadable"
    return "" if mapped else "session files missing"


def _last_cached(path, cache, reader):
    if not path:
        return ""
    questions = cache.setdefault("questions", {})
    try:
        size = Path(path).stat().st_size
    except OSError:
        questions.pop(path, None)
        return ""
    hit = questions.get(path)
    if isinstance(hit, dict) and hit.get("size") == size:
        return hit.get("text", "")
    text = reader(path)
    questions[path] = {"size": size, "text": text}
    return text


def _pane(server, pane):
    if hasattr(server, "pane"):
        return server.pane(pane)
    foreign = getattr(server, "foreign", None)
    return foreign.pane(pane) if foreign is not None else None


def _pane_state(row, pane):
    unit = row.unit if row else None
    if unit:
        return {"unit": unit, **(_json(paths.unit_state(unit), {}) or {})}
    for file in paths.state_dir().glob("*.json"):
        candidate = _json(file, {}) or {}
        if candidate.get("pane_id") == pane:
            return {"unit": file.stem, **candidate}
    if row:
        try:
            return {"unit": row.session, **(_json(paths.unit_state(row.session), {}) or {})}
        except errors.AirshipError:
            pass
    return {}


def undo_import(item: dict) -> bool:
    """Reverse metadata owned by a failed move import, preserving unrelated writes."""
    if item.get("kind") == "file":
        if paths.install_file().exists():
            def forget_file(doc):
                doc["outside"] = [r for r in doc.get("outside", []) if not (
                    r.get("kind") == "session_transcript" and r.get("path") == item["path"]
                    and r.get("digest") == item.get("digest"))]
            store.update_json(paths.install_file(), forget_file)
        return True
    record = item["record"]
    file = Path(record["path"])
    with store.locked(store.lock_path(file)):
        if record["kind"] == "session_index":
            if file.exists():
                lines = file.read_text().splitlines(keepends=True)
                kept = []
                for line in lines:
                    try:
                        row = json.loads(line)
                        owned = isinstance(row, dict) and row.get("id", row.get("thread_id")) == record["session_id"]
                    except ValueError:
                        owned = False
                    if not owned:
                        kept.append(line)
                lines = kept
                if not lines and not record.get("file_existed"):
                    file.unlink()
                else:
                    store.write_text(file, "".join(lines))
        elif record["kind"] == "claude_trust":
            if file.exists():
                data = store.read_json(file, {})
                if data == record.get("after"):
                    if record.get("before") is None:
                        file.unlink()
                    else:
                        store.write_text(file, record["before"])
                else:
                    project = data.get("projects", {}).get(record["key"], {})
                    if project.get("hasTrustDialogAccepted") is not True:
                        return False
                    if record.get("previous") is None:
                        project.pop("hasTrustDialogAccepted", None)
                    else:
                        project["hasTrustDialogAccepted"] = record["previous"]
                    if not project and not record.get("project_existed"):
                        data["projects"].pop(record["key"], None)
                    store.write_json(file, data)
        else:
            return False
    def forget(doc):
        doc["outside"] = [r for r in doc.get("outside", []) if r != record]
    store.update_json(paths.install_file(), forget)
    return True
