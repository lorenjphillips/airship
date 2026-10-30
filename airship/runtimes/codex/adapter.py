"""Codex adapter: argv, sized auto-compact, rollout discovery, dialogs, session carry.

Runtime-specific behaviour stays behind the adapter contract.
"""

from __future__ import annotations


import re
from typing import TYPE_CHECKING

from ...model import Blocked, LaunchPlan, LaunchSpec, Observation, PaneView, Unit
from ..base import ExecEvent, ModelInfo, RuntimeCaps, SessionRef, ToolCheck

if TYPE_CHECKING:
    from ...host.tmux import Server

import json
import os
from pathlib import Path

from ... import errors, paths, store, util
from ...host import procs
from .. import base as _common, caps as _caps, screen
from ..base import Unsupported
from . import dialogs as _dialogs, roster as _roster, session as _session



class Codex:
    """The `codex` runtime adapter (runtimes.md)."""

    name = "codex"
    caps = RuntimeCaps(file_references=True, image_references=True, interrupt=True, hooks=False, session_id_at_launch=False, refresh_mode="compact", exec_mode=True, idle_resume=True, roster_source="native", custom_providers=True)
    min_version = "0"  # Behavioural support is gated by per-version probes.
    blocking_screens: dict[str, list[re.Pattern]] = _dialogs.PATTERNS

    def usage(self, sessions: list[dict]) -> dict:
        from .usage import _Reader
        if not hasattr(self, "_usage_reader"):
            self._usage_reader = _Reader()
        return self._usage_reader.usage(sessions)

    def check(self, *, fresh: bool = False) -> ToolCheck:
        return _common._check(self, fresh)

    def sign_in_status(self) -> bool | None:
        from ...host import _context
        import shutil
        argv = ["codex", "login", "status"]
        argv[0] = shutil.which(argv[0]) or argv[0]
        result = _context._run(argv, timeout=8)
        output = (result.out + result.err).lower()
        if "not logged in" in output:
            return False
        return True if result.ok and "logged in" in output else None

    def sign_in_plan(self) -> dict:
        result = util.run(["codex", "login", "--help"], timeout=5)
        if not result.ok or "--device-auth" not in result.out:
            raise errors.refused("This CLI does not support device sign-in", "sign_in_unsupported",
                                 hint="Update Codex or run codex login in a terminal on this host")
        return {"argv": ["codex", "login", "--device-auth"], "env": {}, "manual_code": False}

    def sign_in_update(self, output: str) -> dict:
        text = screen._SGR.sub("", output)
        update = {}
        if re.search(r"https://auth\.openai\.com/codex/device(?=\s|$)", text):
            update["url"] = "https://auth.openai.com/codex/device"
        code = re.search(r"(?m)^[ \t]*([A-Z0-9]{4}-[A-Z0-9]{4,5})[ \t]*\r?\n", text)
        if code:
            update["device_code"] = code.group(1)
        return update

    def sign_in_input(self, code: str) -> str:
        raise errors.refused("Enter the device code in your browser", "sign_in_unsupported")

    def detect(self, args: str) -> bool:
        return _common._detect(self.name, args)

    def probe(self) -> dict[str, bool]:
        version = self.check().version
        hit = _caps.cached(self.name, version)
        if hit is not None:
            return hit
        flags = _caps.probe(self.name, version, _common._help(self.name) + "\n" + _common._help(self.name, ("exec",)))
        flags["thread_lock"] = (_session._root() / "thread-writer-locks").is_dir()
        _caps.store(self.name, version, flags)
        return flags

    def commands(self, cwd: str, *, refresh: bool = False) -> dict:
        from .commands import discover
        return discover(cwd, refresh=refresh)

    def roster(self, *, refresh: bool = False) -> list[ModelInfo]:
        return _roster.roster(refresh=refresh)

    def context_window(self, model: str | None) -> int | None:
        info = self._model(model)
        return info.window if info else None

    def observed_window(self, state: dict) -> int | None:
        sid = state.get("session_id")
        if not sid:
            return None
        path = state.get("transcript")
        path = path if isinstance(path, str) else None
        if _session._meta(path).get("id") != sid:
            path = _session.rollout_path(sid)
        if _session._meta(path).get("id") != sid:
            return None
        records = _common._tail(path)
        model = next((d["payload"].get("model") for d in reversed(records)
                      if d.get("type") == "turn_context" and isinstance(d.get("payload"), dict)), None)
        if state.get("model") and model and state["model"] != model:
            return None
        for index in range(len(records) - 1, -1, -1):
            record = records[index]
            payload = record.get("payload")
            if not isinstance(payload, dict) or payload.get("type") != "token_count":
                continue
            info = payload.get("info")
            window = info.get("model_context_window") if isinstance(info, dict) else None
            if type(window) is int and window > 0:
                token_model = next((d["payload"].get("model") for d in reversed(records[:index])
                                    if d.get("type") == "turn_context" and isinstance(d.get("payload"), dict)), None)
                if model and token_model and model != token_model:
                    return None
                # Native token_count reports the usable share, while sizing takes the full window.
                import math
                entry = self._model(model or state.get("model"))
                return math.ceil(window / ((entry.compact_pct if entry else None) or 0.95))
        return None

    def efforts(self, model: str | None) -> list[str]:
        m = self._model(model)
        return m.efforts if m else []

    def permission_argv(self, mode: str, unit_mode: str) -> list[str]:
        if mode == "unattended":
            return ["--dangerously-bypass-approvals-and-sandbox"]
        if mode == "auto" and unit_mode != "exec_resume":
            if not self.probe().get("approve_for_me"):
                raise Unsupported("installed CLI does not support auto approvals")
            return ["--approve-for-me"]
        if mode not in ("ask", "auto"):
            raise errors.usage("invalid permission mode", "invalid_value")
        return ["-c", 'sandbox_mode="workspace-write"', "-c", 'approval_policy="never"'] if unit_mode.startswith("exec") else ["-s", "workspace-write", "-a", "on-request"]

    def launch(self, spec: LaunchSpec) -> LaunchPlan:
        return self._plan(spec, False)

    def resume(self, spec: LaunchSpec) -> LaunchPlan:
        if not spec.resume_id:
            raise errors.usage("resume requires a session id")
        return self._plan(spec, True)

    def parse_exec_line(self, line: str) -> ExecEvent | None:
        try:
            return self._exec_event(line)
        except (AttributeError, TypeError, ValueError, OverflowError):
            return None

    def session_id(self, pv: PaneView, state: dict) -> str | None:
        path = self._selected(pv, state, {})
        return _session._meta(path).get("id") if path else None

    def transcript(self, session_id: str, cwd: str) -> str | None:
        return _session.rollout_path(session_id)

    def transcript_source(self, state: dict, cache: dict):
        from .transcript import source
        return source(self, state, cache)

    def transcript_parser(self, session_id: str):
        from .transcript import CodexParser
        return CodexParser(session_id)

    def statusline(self, payload: bytes, *, unit: str | None, launch_id: str | None, command: str | None) -> util.Proc:
        return util.Proc(0, "", "")

    def hook_settings(self, spec: LaunchSpec, hook_cmd: list[str]) -> dict | None:
        return None

    def normalize_hook(self, event: str, payload: dict) -> tuple[str, dict]:
        return event, dict(payload)

    def hook_response(self, event: str, result: dict | None) -> dict | None:
        return None

    def observe(self, pv: PaneView, state: dict, cache: dict) -> Observation:
        return self._observe(pv, state, cache)

    def blocked(self, pv: PaneView, state: dict) -> Blocked | None:
        return _dialogs.detect(_common._screen(pv))

    def dialog_key(self, pv: PaneView, choice: int) -> str | None:
        return _dialogs.choose_key(_common._screen(pv), choice)

    def idle_reason(self, obs: Observation, pv: PaneView) -> str:
        return _common._gate(self, obs, pv) or ("busy" if screen.busy_hint(_common._screen(pv)) or (obs.reason != "Ready for first message" and self._recent(pv, {})) else "")

    def ready_for_input(self, pv: PaneView, state: dict, obs: Observation) -> str:
        reason = _common._ready(self, pv, state, obs)
        if reason in ("not running", "moving", "refreshing", "dialog open", "starting", "busy"):
            return reason
        return "busy" if screen.busy_hint(_common._screen(pv)) or (obs.reason != "Ready for first message" and self._recent(pv, state)) else reason

    def ctx_tokens(self, transcript: str | None) -> int | None:
        return _session.ctx_tokens(transcript)

    def refresh_text(self, request: str) -> str:
        return "/compact"

    def clear_text(self) -> str:
        return "/clear"

    def attachment_text(self, text: str, attachments: list[dict]) -> str:
        lines = ['Read the attached files; use view_image for image paths.']
        for item in attachments:
            reference = '@' + json.dumps(item['host_path'], ensure_ascii=False)
            if item.get('line_start'):
                reference += f" (lines {item['line_start']}–{item['line_end']}, inclusive)"
            lines.append(reference)
        return text + ('\n\n' if text else '') + '\n'.join(lines)

    def send(self, server: "Server", pane: str, text: str) -> None:
        _common._send(self, server, pane, text, 0.6)

    def submitted(self, server: "Server", pane: str, state: dict, t0: float) -> bool:
        frame = server.capture(pane, escapes=True)
        path = state.get("transcript") or self.transcript(state.get("session_id"), state.get("dir", ""))
        if not path:
            row = _common._pane(server, pane)
            if row and not row.pane_dead:
                pv = PaneView(row, procs.proc_tree(row.pane_pid or 0, procs.proc_table()), server.capture)
                path = self._selected(pv, state, {})
        turn = _session.turn(path)
        started = turn.get("started")
        return not screen.input_draft(frame) and bool(screen.busy_hint(frame) or started is not None and started >= t0)

    def interrupt(self, server: "Server", pane: str) -> None:
        _common._interrupt(self, server, pane)

    def session_ref(self, unit: Unit, pv: PaneView | None) -> SessionRef:
        return self._session_ref(unit, pv)

    def session_quiescent(self, ref: SessionRef) -> str:
        if any(procs.pid_alive(pid) for pid in ref.open_by) or _common._holders(ref.files):
            return "session is held open"
        lock = _session._root() / "thread-writer-locks" / (str(ref.id) + ".lock")
        if _common._holders([str(lock)], writable=False):
            return "session writer lock is held open"
        if self.probe().get("agents_json"):
            result = util.run(["codex", "agents", "--json"], timeout=5)
            if result.ok and ref.id and ref.id in result.out:
                return "session is listed by agents"
        return _common._stable(ref.files)

    def export_session(self, ref: SessionRef, out_dir: str) -> dict:
        blob = _common._export(self, ref, out_dir, _session._root() / "sessions")
        for line in _common._tail(_session._root() / "session_index.jsonl"):
            if line.get("id", line.get("thread_id")) == ref.id:
                blob["index_line"] = line
        return blob

    def import_session(self, blob: dict, bundle_dir: str, dest_cwd: str) -> list[dict]:
        return self._import(blob, bundle_dir, dest_cwd)

    def carry_strategy(self, ref: SessionRef, dest_facts: dict) -> tuple[str, str]:
        if not ref.id:
            return "fresh", "no session"
        version = dest_facts.get("version") or dest_facts.get("runtime_version")
        if version and _common._version(version) < _common._version(self.min_version):
            return "handoff", "destination runtime is below minimum version"
        return ("resume", "rollout available") if ref.files else ("handoff", "history only in thread store")

    def verify_resumed(self, pv: PaneView, session_id: str, t0: float, size0: int) -> str:
        return self._verify(pv, session_id, t0, size0)

    def verify_session_files(self, blob: dict, dest_cwd: str) -> str:
        if not blob.get("id") or not self.transcript(blob["id"], dest_cwd):
            return "session rollout missing"
        mapped = [(entry, _session._root() / "sessions" / _common._relative(entry)) for entry in blob.get("files", [])]
        return _common._verified_files(blob, mapped)

    def last_step(self, transcript: str | None) -> str:
        return _session.last_step(transcript)

    def parse_observed(self, argv: list[str]) -> dict:
        return self._observed(argv)


    def _plan(self, spec, resuming):
        directory = Path(spec.unit_dir)
        argv = ["codex"]
        files, notes = {}, []
        if spec.mode == "exec":
            argv += ["exec"]
            if resuming:
                argv += ["resume"]
            argv += ["--json", "-o", str(directory / "last-message.txt")]
            if not resuming:
                argv += ["-C", spec.cwd]
                for d in spec.extra_dirs:
                    argv += ["--add-dir", d]
        if spec.brief is not None:
            files[str(directory / "brief.md")] = spec.brief
            argv += ["-c", "developer_instructions=" + json.dumps(spec.brief, ensure_ascii=False)]
        if spec.provider:
            from .providers import overrides
            argv += overrides(spec.provider)
        if spec.model is not None:
            argv += ["-m", spec.model]
        if spec.effort is not None:
            efforts = [] if spec.provider else self.efforts(spec.model)
            if efforts and spec.effort not in efforts:
                raise errors.usage("invalid effort; valid: " + ", ".join(efforts), "invalid_effort")
            argv += ["-c", "model_reasoning_effort=" + json.dumps(spec.effort)]
        argv += ["-c", "check_for_update_on_startup=false"]
        if spec.ctx_limit is not None:
            model = self._model(spec.model)
            observed = self.observed_window({"session_id": spec.resume_id, "model": spec.model}) if resuming and not spec.provider else None
            if observed:
                model = ModelInfo.from_json(model.to_json()) if model else ModelInfo(id=spec.model or "")
                model.window = observed
                model.max_window = max(observed, model.max_window or 0)
                model.window_source = "observed"
            for key, value in _window(model, spec.ctx_limit).items():
                argv += ["-c", key + "=" + str(value)]
            if not model:
                notes.append("window_source: assumed")
        if self.probe().get("trust_override"):
            argv += ["-c", "projects." + json.dumps(_common._trust_root(spec.cwd)) + '.trust_level="trusted"']
        permission_mode = "exec_resume" if spec.mode == "exec" and resuming else spec.mode
        if spec.env.get("AIRSHIP_ACCESS", "write") == "read":
            argv += ["-c", 'sandbox_mode="read-only"', "-c",
                     'approval_policy="never"' if spec.mode == "exec" else 'approval_policy="on-request"']
        else:
            argv += self.permission_argv(spec.permission, permission_mode)
        if spec.permission == "auto" and permission_mode == "exec_resume":
            notes.append("auto unsupported for exec resume: ask")
        if resuming and spec.mode == "tui":
            argv += ["-c", 'tui.resume_cwd="current"', "resume", spec.resume_id]
        elif resuming:
            argv.append(spec.resume_id)
        stdin = None
        if spec.mode == "exec":
            if resuming:
                stdin = "/dev/null"
                if spec.prompt is not None:
                    argv += ["--", spec.prompt]
            else:
                argv.append("-")
                stdin = str(directory / "prompt.md")
                files[stdin] = spec.prompt or ""
        elif spec.prompt is not None:
            argv += ["--", spec.prompt]
        plan = LaunchPlan(argv, dict(spec.env), files, stdin, spec.resume_id if resuming else None, notes)
        if spec.provider:
            plan.secret_env = {"AIRSHIP_PROVIDER_KEY": spec.provider["id"]}
        return plan

    def _selected(self, pv, state, cache):
        ps = _common._runtime_procs(self, pv)
        if not ps:
            return None
        pid = ps[0]["pid"]
        key = pv.row.socket + ":" + pv.row.pane_id
        rollouts = cache.setdefault("rollouts", {})
        hit = rollouts.get(key) or {}
        identity = [pid, state.get("launch_id"), os.path.realpath(state.get("dir") or pv.row.cwd)]
        if hit.get("identity") == identity and 0 <= util.now() - hit.get("at", 0) < 600 and hit.get("path") and Path(hit["path"]).is_file():
            return hit["path"]
        # Include child writers, but never another process tree's rollouts.
        tree = procs.proc_tree(pid, pv.procs)
        candidates = _session.open_rollouts([p["pid"] for p in tree] or [pid])
        path = _session.select(candidates, state.get("dir") or pv.row.cwd)
        reason = "" if path else ("ambiguous: %d rollouts" % len(candidates) if len(candidates) > 1 else "codex session not determinable: send it a first prompt")
        rollouts[key] = {"identity": identity, "path": path, "at": util.now(), "reason": reason}
        return path

    def _observe(self, pv, state, cache):
        frame = _common._screen(pv)
        path = self._selected(pv, state, cache)
        # A stored exact id is useful after process exit, never a recency guess.
        if not path and not _common._runtime_procs(self, pv):
            path = self.transcript(state.get("session_id"), pv.row.cwd)
        sid = _session._meta(path).get("id") if path else None
        turn = _session.turn(path)
        b = self.blocked(pv, state)
        last = _common._last_cached(path, cache, self.last_step)
        if not last:
            bullets = [l.strip()[2:].strip() for l in frame.splitlines() if l.strip().startswith("• ")]
            bullets = [b for b in bullets if not b.startswith("Working")]
            prose = [b for b in bullets if b.split(" ", 1)[0] not in ("Ran", "Explored", "Edited", "Read", "Search", "Waited")]
            last = ((prose or bullets) or [""])[-1]
        active = turn.get("active")
        if b:
            activity, reason = "needs_you", b.text
        elif active is True or screen.busy_hint(frame):
            # The live TUI can advance before the rollout's next task_started is
            # flushed. Its interrupt indicator overrides an older completed turn.
            activity, reason = "working", ""
        elif active is None and not last and screen.composer_visible(frame):
            activity, reason = "idle", "Ready for first message"
        elif active is None and self._recent(pv, state):
            activity, reason = "working", ""
        elif not path and state.get("started") and util.now() - state["started"] < 60 and not re.search(r"^[\s│]*[›❯>]", frame, re.M):
            activity, reason = "starting", "waiting for input box"
        elif not path and not frame and not _common._runtime_procs(self, pv):
            activity, reason = "unknown", "runtime process not found"
        else:
            question = screen.question_tail(last)
            activity, reason = ("asked", question) if question else ("idle", "")
        model = next(((d.get("payload") or {}).get("model") for d in reversed(_common._tail(path))
                      if (d.get("payload") or {}).get("model")), None)
        since = turn.get("completed") or _common._epoch(turn.get("started")) or _common._epoch(pv.row.tags.get("window_activity")) or state.get("updated")
        return Observation(activity, reason, since, b,
                           screen.input_draft(frame), active, sid, path, self.ctx_tokens(path), last, model)

    def _recent(self, pv, state):
        return _common._recent(pv, state)

    def _exec_event(self, line):
        try:
            d = json.loads(line)
        except (ValueError, TypeError):
            return None
        if not isinstance(d, dict):
            return None
        kind, p = d.get("type"), d.get("payload") or {}
        sid = d.get("thread_id") or d.get("session_id")
        if kind in ("thread.started", "session", "session_meta"):
            return ExecEvent(sid or p.get("id"), "session")
        item = d.get("item") or {}
        text = item.get("text") or d.get("message") or p.get("message") or ""
        if kind in ("error", "turn.failed"):
            text = text or str(d.get("error") or "")
        if item.get("type") != "agent_message" and re.search(r"sandbox.*denied|denied.*sandbox|permission denied|approval.*denied|rejected by", str(d), re.I):
            return ExecEvent(sid, "denied", str(text or d))
        if p.get("type") == "token_count" or kind == "token_count":
            info = (p.get("info") or d.get("info") or {}).get("last_token_usage") or {}
            return ExecEvent(sid, "tokens", tokens=info.get("input_tokens"))
        if kind in ("turn.completed", "turn.failed", "error"):
            return ExecEvent(sid, "done" if kind == "turn.completed" else "error", str(text), (d.get("usage") or {}).get("input_tokens"))
        if kind in ("item.completed", "item.started", "item.updated"):
            return ExecEvent(sid, "message" if item.get("type") == "agent_message" else "tool", str(text))
        return None

    def _session_ref(self, unit, pv):
        path = (self._selected(pv, {}, {}) if pv else None) or self.transcript(unit.session_id, unit.dir)
        sid = _session._meta(path).get("id") if path else unit.session_id
        files = [Path(path)] if path else []
        if sid:
            for child in (_session._root() / "sessions").rglob("rollout-*.jsonl*"):
                meta = _session._meta(child)
                source = meta.get("source") or {}
                nested = source.get("subagent", {}) if isinstance(source, dict) else {}
                spawn = nested.get("thread_spawn", {}) if isinstance(nested, dict) else {}
                parent = meta.get("parent_thread_id") or (spawn.get("parent_thread_id") if isinstance(spawn, dict) else None)
                if parent == sid:
                    files.append(child)
        files = list(dict.fromkeys(files))
        names = [str(f) for f in files]
        lock = _session._root() / "thread-writer-locks" / (str(sid) + ".lock")
        return SessionRef(sid, names, sum(f.stat().st_size for f in files), sorted({*_common._holders(names), *_common._holders([str(lock)], writable=False)}), self.check().version)

    def _import(self, blob, bundle_dir, dest_cwd):
        pairs = []
        root = _session._root() / "sessions"
        for entry in blob.get("files", []):
            rel = _common._relative(entry)
            if not _session.is_rollout(str(rel)):
                raise errors.refused("invalid rollout bundle path", "preflight_failed")
            pairs.append((Path(bundle_dir) / rel, root / rel))
        created = _common._import_pairs(pairs, bundle_dir, root)
        line = blob.get("index_line")
        if line:
            index = _session._root() / "session_index.jsonl"
            with store.locked(store.lock_path(index)):
                if not any(d.get("id", d.get("thread_id")) == blob.get("id") for d in _common._tail(index)):
                    entry = {"kind": "session_index", "path": str(index), "session_id": blob.get("id"),
                             "written_at": util.now(), "row": line, "file_existed": index.exists()}
                    store.append_jsonl(index, line)
                    created.append({"kind": "runtime_edit", "path": str(index), "record": entry})
                    def journal(doc):
                        if not any(r.get("kind") == "session_index" and r.get("session_id") == blob.get("id") for r in doc.setdefault("outside", [])):
                            doc["outside"].append(entry)
                    store.update_json(paths.install_file(), journal)
        return created

    def _verify(self, pv, sid, t0, size0):
        b = self.blocked(pv, {})
        if b and b.kind in ("login", "trust", "picker"):
            return b.kind + " dialog open"
        path = self._selected(pv, {}, {})
        if not path:
            return "waiting for open rollout"
        if _session._meta(path).get("id") != sid:
            return "different session id"
        obs = self.observe(pv, {}, {})
        return "" if b and b.kind == "permission" else (self.idle_reason(obs, pv) or ("draft in input" if obs.draft else ""))

    def _observed(self, argv):
        argv = argv[:argv.index("--")] if "--" in argv else argv
        cfg = {}
        for i, arg in enumerate(argv):
            raw = argv[i + 1] if arg in ("-c", "--config") and i + 1 < len(argv) else (arg.split("=", 1)[1] if arg.startswith(("-c=", "--config=")) else "")
            if "=" in raw:
                key, value = raw.split("=", 1)
                cfg[key] = value.strip('"\'')
        permission = "ask"
        if "--dangerously-bypass-approvals-and-sandbox" in argv:
            permission = "unattended"
        elif "--approve-for-me" in argv:
            permission = "auto"
        elif (procs.arg_value(argv, "-s", "--sandbox") or cfg.get("sandbox_mode")) == "danger-full-access":
            permission = "unattended"
        return {"model": procs.arg_value(argv, "-m", "--model"), "effort": cfg.get("model_reasoning_effort"), "permission": permission}

    def _model(self, model):
        models = self.roster()
        if model is None:
            import tomllib
            try:
                with open(_session._root() / "config.toml", "rb") as f:
                    model = tomllib.load(f).get("model")
            except (OSError, ValueError):
                pass
            if model is None:
                return next((m for m in models if not m.hidden), None)
        return next((m for m in models if m.id == model), None)


def size_window(window: int | None, limit: int | None) -> dict:
    """`-c model_context_window=…` and `model_auto_compact_token_limit=…` for a resolved ctx limit
    (runtimes.md §3.3; ported window math, including the 272K fallback). {} when no limit resolves."""
    return _window(window, limit)


def _window(model, limit):
    if limit is None:
        return {}
    base = (model.window if isinstance(model, ModelInfo) else model) or 272_000
    top = max(base, (model.max_window if isinstance(model, ModelInfo) else base) or base)
    pct = (model.compact_pct if isinstance(model, ModelInfo) else None) or 0.95
    upper = int(top * pct) - 30_000
    if not isinstance(limit, int) or not 50_000 <= limit <= upper:
        raise errors.usage(f"context limit must be between 50000 and {upper}", "invalid_ctx_limit")
    window = min(top, max(base, int(limit / pct) + 60_000))
    return {"model_context_window": window, "model_auto_compact_token_limit": min(limit, int(window * pct) - 30_000)}
