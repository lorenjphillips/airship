"""Claude Code adapter: argv, per-session settings and hooks, transcripts, dialogs, session carry.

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
import uuid
from pathlib import Path

from ... import errors, paths, store, util
from ...host import procs
from .. import base as _common, caps as _caps, screen
from ..base import Unsupported
from . import dialogs as _dialogs, roster as _roster, session as _session



class Claude:
    """The `claude` runtime adapter (runtimes.md)."""

    name = "claude"
    caps = RuntimeCaps(file_references=True, image_references=True, interrupt=True, hooks=True, session_id_at_launch=True, refresh_mode="handoff", exec_mode=True, idle_resume=True, roster_source="merged")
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
        argv = ["claude", "auth", "status", "--json"]
        argv[0] = shutil.which(argv[0]) or argv[0]
        result = _context._run(argv, timeout=8)
        return self._auth_status(result)

    @staticmethod
    def _auth_status(result):
        try:
            logged_in = json.loads(result.out).get("loggedIn")
        except (ValueError, AttributeError):
            return None
        return logged_in if type(logged_in) is bool and (not logged_in or result.ok) else None

    def _login_detail(self, logged_in, managed, detail):
        from ...host import platform
        if platform.os_name() != "macos" or not managed or logged_in is None:
            return detail
        # Compare native status only; never inspect either credential store. A shell
        # result explains a mismatch but never overrides the managed verdict.
        shell = self._auth_status(util.run(["claude", "auth", "status", "--json"], timeout=8))
        label = {True: "logged in", False: "not logged in", None: "login state unknown"}[shell]
        detail += f"; shell context: {label}"
        if shell is not None and shell != logged_in:
            detail += (". macOS credential stores differ: managed sessions in the GUI service context "
                       "use the login keychain; sessions from an SSH shell use file credentials. "
                       "Signing in to one store does not sign in to the other")
        return detail

    def sign_in_plan(self) -> dict:
        result = util.run(["claude", "auth", "login", "--help"], timeout=5)
        if not result.ok:
            raise errors.refused("This CLI needs terminal sign-in", "sign_in_unsupported",
                                 hint="Run claude auth login in a terminal on this host")
        return {"argv": ["claude", "auth", "login"], "env": {"BROWSER": "/usr/bin/false"},
                "manual_code": True}

    def sign_in_update(self, output: str) -> dict:
        from urllib.parse import parse_qsl, urlsplit

        text = screen._SGR.sub("", output)
        update = {}
        for match in re.finditer(r"https://[^\s<>\x00-\x1f]+(?=[\s<>\x00-\x1f])", text):
            candidate = match.group().rstrip(".,)")
            try:
                url = urlsplit(candidate)
                parameters = parse_qsl(url.query, keep_blank_values=True)
                allowed = {"response_type", "client_id", "redirect_uri", "scope", "code_challenge",
                           "code_challenge_method", "state", "orgUUID", "code", "login_method"}
                if ((url.netloc, url.path) in {("claude.ai", "/oauth/authorize"), ("console.anthropic.com", "/oauth/authorize"),
                                               ("platform.claude.com", "/oauth/authorize"), ("claude.com", "/cai/oauth/authorize")}
                        and not url.fragment
                        and parameters and all(key in allowed and (key != "code" or value == "true")
                                               for key, value in parameters)
                        and any(key == "state" and value for key, value in parameters)):
                    update["url"] = candidate
            except ValueError:
                continue
        if "paste code here" in text.lower() or "paste the code" in text.lower():
            update["input_required"] = True
        return update

    def sign_in_input(self, code: str) -> str:
        if not re.fullmatch(r"[A-Za-z0-9_-]{8,512}#[A-Za-z0-9_-]{8,256}", code):
            raise errors.usage("Paste the complete browser return code, including its state", "invalid_value")
        return code + "\n"

    def detect(self, args: str) -> bool:
        return _common._detect(self.name, args)

    def probe(self) -> dict[str, bool]:
        version = self.check().version
        hit = _caps.cached(self.name, version)
        if hit is not None:
            return {**hit, "hooks_blocked": _session.hooks_blocked()}
        flags = _caps.probe(self.name, version, _common._help(self.name) + "\n" + _common._help(self.name, ("exec",)))
        if "agents" in _common._help(self.name):
            result = util.run([self.name, "agents", "--json"], timeout=5)
            try:
                flags["agents_json"] = result.ok and isinstance(json.loads(result.out), (list, dict))
            except ValueError:
                pass
        _caps.store(self.name, version, flags)
        return {**flags, "hooks_blocked": _session.hooks_blocked()}

    def commands(self, cwd: str, *, refresh: bool = False) -> dict:
        from .commands import discover
        return discover(cwd, refresh=refresh)

    def roster(self, *, refresh: bool = False) -> list[ModelInfo]:
        return _roster.roster(refresh=refresh)

    def context_window(self, model: str | None) -> int | None:
        m = next((m for m in self.roster() if m.id == model), None)
        return m.window if m else (1_000_000 if (model or "").endswith("[1m]") else 200_000)

    def observed_window(self, state: dict) -> int | None:
        snapshot = state.get("context_snapshot")
        if not isinstance(snapshot, dict) or not state.get("session_id") or snapshot.get("session_id") != state["session_id"]:
            return None
        window = snapshot.get("window")
        return window if type(window) is int and window > 0 else None

    def efforts(self, model: str | None) -> list[str]:
        return _roster._efforts()

    def permission_argv(self, mode: str, unit_mode: str) -> list[str]:
        if mode == "unattended":
            return ["--dangerously-skip-permissions"]
        if mode == "auto":
            flags = self.probe()
            if not flags.get("permission_modes") or (unit_mode == "exec" and not flags.get("permission_prompts")):
                raise Unsupported("installed CLI does not support auto permissions")
            return ["--permission-mode", "auto"] + (["--permission-prompts", "none"] if unit_mode == "exec" else [])
        if mode != "ask":
            raise errors.usage("invalid permission mode", "invalid_value")
        return ["--permission-mode", "dontAsk" if unit_mode == "exec" else "acceptEdits"]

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
        record = self._record(pv)
        return record.get("sessionId") or state.get("session_id")

    def transcript(self, session_id: str, cwd: str) -> str | None:
        return _session.transcript(session_id, cwd)

    def transcript_source(self, state: dict, cache: dict):
        from .transcript import source
        return source(self, state, cache)

    def transcript_parser(self, session_id: str):
        from .transcript import ClaudeParser
        return ClaudeParser(session_id)

    def statusline(self, payload: bytes, *, unit: str | None, launch_id: str | None, command: str | None) -> util.Proc:
        from .statusline import _run
        return _run(self.name, payload, unit=unit, launch_id=launch_id, command=command)

    def hook_settings(self, spec: LaunchSpec, hook_cmd: list[str]) -> dict | None:
        return _session.settings_for(spec, hook_cmd)

    def normalize_hook(self, event: str, payload: dict) -> tuple[str, dict]:
        return _session.map_hook(event, payload)

    def hook_response(self, event: str, result: dict | None) -> dict | None:
        if not result:
            return None
        if event in ("SessionStart", "session_start"):
            text = result.get("additionalContext", result.get("context", ""))
            return {"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": text}} if text else None
        if event in ("Stop", "stop") and (result.get("decision") == "block" or result.get("block")):
            return {"decision": "block", "reason": result.get("reason", "")}
        return None

    def observe(self, pv: PaneView, state: dict, cache: dict) -> Observation:
        return self._observe(pv, state, cache)

    def blocked(self, pv: PaneView, state: dict) -> Blocked | None:
        b = _dialogs.detect(_common._screen(pv))
        if b:
            return b
        if screen.composer_visible(_common._screen(pv)):
            return None
        record = self._record(pv)
        if state.get("blocked") and state.get("state") == "waiting" and state.get("notify_type") not in ("idle_prompt", "auth_success"):
            value = state["blocked"]
            return value if isinstance(value, Blocked) else Blocked.from_json(value)
        if record.get("status") == "waiting" and record.get("waitingFor") != "idle_prompt":
            text = str(record.get("waitingFor") or "Waiting for input")
            return _common._blocked("question" if "question" in text.lower() else "permission", text, source="session")
        return None

    def dialog_key(self, pv: PaneView, choice: int) -> str | None:
        return _dialogs.choose_key(_common._screen(pv), choice)

    def idle_reason(self, obs: Observation, pv: PaneView) -> str:
        return _common._gate(self, obs, pv)

    def ready_for_input(self, pv: PaneView, state: dict, obs: Observation) -> str:
        return _common._ready(self, pv, state, obs)

    def ctx_tokens(self, transcript: str | None) -> int | None:
        return _session.ctx_tokens(transcript)

    def refresh_text(self, request: str) -> str:
        return request

    def clear_text(self) -> str:
        return "/clear"

    def attachment_text(self, text: str, attachments: list[dict]) -> str:
        lines = ['Read the attached files with Read (images are file-backed visual context).']
        for item in attachments:
            reference = '@' + json.dumps(item['host_path'], ensure_ascii=False)
            if item.get('line_start'):
                reference += f" (lines {item['line_start']}–{item['line_end']}, inclusive)"
            lines.append(reference)
        return text + ('\n\n' if text else '') + '\n'.join(lines)

    def send(self, server: "Server", pane: str, text: str) -> None:
        _common._send(self, server, pane, text, 0.4)

    def submitted(self, server: "Server", pane: str, state: dict, t0: float) -> bool:
        unit = state.get("unit") or state.get("name")
        row = _common._pane(server, pane)
        unit = unit or _common._pane_state(row, pane).get("unit")
        fresh = _common._json(paths.unit_state(unit), {}) if unit else state
        if (fresh or {}).get("submitted_at", 0) >= t0:
            return True
        if (fresh or {}).get("in_place"):
            frame = server.capture(pane, escapes=True)
            return not screen.input_draft(frame) and bool(screen.busy_hint(frame))
        return False

    def interrupt(self, server: "Server", pane: str) -> None:
        _common._interrupt(self, server, pane)

    def session_ref(self, unit: Unit, pv: PaneView | None) -> SessionRef:
        return self._session_ref(unit, pv)

    def session_quiescent(self, ref: SessionRef) -> str:
        if any(procs.pid_alive(pid) for pid in ref.open_by) or _common._holders(ref.files):
            return "session is held open"
        for p in (_session._root() / "sessions").glob("*.json"):
            rec = _common._json(p, {}) or {}
            if rec.get("sessionId") == ref.id and isinstance(rec.get("pid"), int) and procs.pid_alive(rec["pid"]):
                return "session is live"
        if self.probe().get("agents_json"):
            p = util.run(["claude", "agents", "--json"], timeout=5)
            if p.ok and ref.id and ref.id in p.out:
                return "session is listed by agents"
        return _common._stable(ref.files)

    def export_session(self, ref: SessionRef, out_dir: str) -> dict:
        return _common._export(self, ref, out_dir, _session._root())

    def import_session(self, blob: dict, bundle_dir: str, dest_cwd: str) -> list[dict]:
        return self._import(blob, bundle_dir, dest_cwd)

    def carry_strategy(self, ref: SessionRef, dest_facts: dict) -> tuple[str, str]:
        return ("fresh", "no session") if not ref.id else (("resume", "transcript available") if ref.files else ("handoff", "transcript unavailable"))

    def verify_resumed(self, pv: PaneView, session_id: str, t0: float, size0: int) -> str:
        return self._verify(pv, session_id, t0, size0)

    def verify_session_files(self, blob: dict, dest_cwd: str) -> str:
        if not blob.get("id") or not self.transcript(blob["id"], dest_cwd):
            return "session transcript missing"
        mapped = []
        for entry in blob.get("files", []):
            rel = _common._relative(entry)
            if rel.parts[0] == "projects" and len(rel.parts) >= 3:
                rel = Path("projects") / _session.project_key(dest_cwd) / Path(*rel.parts[2:])
            mapped.append((entry, _session._root() / rel))
        return _common._verified_files(blob, mapped)

    def last_step(self, transcript: str | None) -> str:
        return _session.last_assistant_text(transcript)

    def parse_observed(self, argv: list[str]) -> dict:
        return self._observed(argv)

    def _plan(self, spec, resuming):
        sid = spec.resume_id if resuming else spec.session_id or str(uuid.uuid4())
        directory = Path(spec.unit_dir)
        argv = ["claude"]
        files = {}
        if spec.mode == "exec":
            argv += ["-p", "--output-format", "stream-json", "--verbose"]
        argv += ["--resume" if resuming else "--session-id", sid]
        hook_cmd = [spec.env["AIRSHIP_BIN"]] if spec.env.get("AIRSHIP_BIN") else paths.self_argv()
        settings = self.hook_settings(spec, [*hook_cmd, "hook", self.name])
        files[str(directory / "settings.json")] = json.dumps(settings, ensure_ascii=False) + "\n"
        argv += ["--settings", str(directory / "settings.json")]
        if spec.brief is not None:
            files[str(directory / "brief.md")] = spec.brief
            argv += ["--append-system-prompt-file", str(directory / "brief.md")]
        for d in dict.fromkeys([spec.unit_dir, *spec.extra_dirs]):
            argv += ["--add-dir", d]
        if spec.skills_dir:
            argv += ["--plugin-dir", spec.skills_dir]
        if spec.model is not None:
            argv += ["--model", spec.model]
        if spec.effort is not None:
            efforts = self.efforts(spec.model)
            if efforts and spec.effort not in efforts:
                raise errors.usage("invalid effort; valid: " + ", ".join(efforts), "invalid_effort")
            argv += ["--effort", spec.effort]
        if spec.mode == "tui":
            argv += ["-n", spec.unit]
            self._trust_folder(spec.cwd)
        read_only = spec.env.get("AIRSHIP_ACCESS", "write") == "read"
        argv += self.permission_argv("ask" if read_only else spec.permission, spec.mode)
        if read_only:
            argv += ["--disallowedTools", "Edit", "Write", "NotebookEdit"]
        if spec.mode == "exec" and (spec.permission == "ask" or read_only):
            tools = ["Read", "Glob", "Grep", *([] if read_only else ["Edit", "Write"]), *("Bash(" + p + ":*)" for p in spec.allow)]
            argv += ["--allowedTools", *tools]
        stdin = None
        if spec.mode == "exec":
            if resuming:
                stdin = "/dev/null"
                if spec.prompt is not None:
                    argv += ["--", spec.prompt]
            else:
                stdin = str(directory / "prompt.md")
                files[stdin] = spec.prompt or ""
        elif spec.prompt is not None:
            argv += ["--", spec.prompt]
        return LaunchPlan(argv, dict(spec.env), files, stdin, sid)

    def _record(self, pv):
        for proc in _common._runtime_procs(self, pv):
            rec = _session.pid_session(proc["pid"])
            if not rec:
                continue
            tmux = rec.get("tmux")
            if isinstance(tmux, dict):
                pane = tmux.get("pane") or tmux.get("pane_id") or tmux.get("paneId")
                if pane and pane != pv.row.pane_id:
                    continue
            elif isinstance(tmux, str) and "%" in tmux and pv.row.pane_id not in re.findall(r"%\d+", tmux):
                continue
            return rec
        return {}

    def _observe(self, pv, state, cache):
        frame = _common._screen(pv)
        rec = self._record(pv)
        sid = rec.get("sessionId") or state.get("session_id")
        transcript = state.get("transcript") or (self.transcript(sid, pv.row.cwd) if sid else None)
        last = state.get("last_message") or _common._last_cached(transcript, cache, self.last_step)
        b = self.blocked(pv, state)
        hook = None if state.get("hooks_disabled") else state.get("state")
        native = rec.get("status")
        since = (_common._epoch(rec.get("statusUpdatedAt")) or state.get("updated")
                 or _common._epoch(pv.row.tags.get("window_activity")))
        if b:
            activity, reason, active = "needs_you", b.text, False
        elif hook == "working" or (hook not in ("idle", "waiting") and native == "busy"):
            activity, reason, active = "working", "", True
        elif hook == "waiting" and not screen.composer_visible(frame) and state.get("notify_type") not in ("idle_prompt", "auth_success"):
            b = _common._blocked("permission", state.get("last_message") or "Waiting for input", source="hook")
            activity, reason, active = "needs_you", b.text, False
        elif not native and hook not in ("idle", "waiting") and (screen.busy_hint(frame) or _common._recent(pv, state)):
            activity, reason, active = "working", "", True
        elif not rec and not state.get("hooks_disabled") and hook not in ("idle", "waiting") and state.get("started") and util.now() - state["started"] < 60:
            activity, reason, active = "starting", "waiting for session start", None
        elif not _common._runtime_procs(self, pv) and not rec and not frame:
            activity, reason, active = "unknown", "runtime process not found", None
        else:
            q = screen.question_tail(last)
            activity, reason, active = ("asked", q, False) if q else ("idle", "a background shell is running" if native == "shell" else "", False)
        model = None
        for d in reversed(_common._tail(transcript)):
            model = (d.get("message") or {}).get("model")
            if model:
                break
        return Observation(activity, reason, since, b, screen.input_draft(frame), active, sid, transcript,
                           self.ctx_tokens(transcript), last or screen.last_line(frame), model)

    def _exec_event(self, line):
        try:
            d = json.loads(line)
        except (ValueError, TypeError):
            return None
        if not isinstance(d, dict):
            return None
        sid, kind = d.get("session_id"), d.get("type")
        if kind == "system" and d.get("subtype") == "init":
            return ExecEvent(sid, "session")
        if kind == "assistant":
            content = (d.get("message") or {}).get("content") or []
            text = "\n".join(c.get("text", "") for c in content if isinstance(c, dict) and c.get("type") == "text")
            return ExecEvent(sid, "message" if text else "tool", text)
        if kind == "result":
            if d.get("permission_denials"):
                return ExecEvent(sid, "denied", json.dumps(d["permission_denials"], ensure_ascii=False))
            u = d.get("usage") or {}
            tokens = sum(u.get(k, 0) for k in ("input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens")) if u else None
            return ExecEvent(sid, "error" if d.get("is_error") else "done", d.get("result") or "", tokens)
        if d.get("usage"):
            return ExecEvent(sid, "tokens", tokens=d["usage"].get("input_tokens"))
        return None

    def _session_ref(self, unit, pv):
        sid = self.session_id(pv, {"session_id": unit.session_id}) if pv else unit.session_id
        state = _common._json(paths.unit_state(unit.name), {}) or {}
        path = state.get("transcript") if sid and state.get("session_id") == sid else None
        path = path if isinstance(path, str) and Path(path).is_file() else (self.transcript(sid, unit.dir) if sid else None)
        files = [Path(path)] if path else []
        warnings = []
        if path:
            candidates = [Path(path).with_suffix(""), _session._root() / "file-history" / sid]
            for directory in candidates:
                if directory.is_symlink():
                    warnings.append(str(directory))
                    continue
                nested = [f for f in directory.rglob("*") if f.is_file() or f.is_symlink()] if directory.is_dir() else []
                if directory.parent.name != "file-history" or sum(f.lstat().st_size for f in nested) <= 50 * 1024 * 1024:
                    warnings.extend(str(f) for f in nested if f.is_symlink())
                    files.extend(f for f in nested if not f.is_symlink())
            files.extend((_session._root() / "todos").glob(sid + "-*.json"))
        warnings.extend(str(f) for f in files if f.is_symlink())
        files = [f for f in files if not f.is_symlink()]
        names = [str(f) for f in files]
        return SessionRef(sid, names, sum(f.stat().st_size for f in files), _common._holders(names),
                          self.check().version, warnings=warnings)

    def _import(self, blob, bundle_dir, dest_cwd):
        pairs = []
        root = _session._root()
        for entry in blob.get("files", []):
            rel = _common._relative(entry)
            if rel.parts[0] == "projects" and len(rel.parts) >= 3:
                rel = Path("projects") / _session.project_key(dest_cwd) / Path(*rel.parts[2:])
            elif rel.parts[0] not in ("todos", "file-history"):
                raise errors.refused("invalid transcript bundle path", "preflight_failed")
            source = Path(bundle_dir) / _common._relative(entry)
            pairs.append((source, root / rel))
        created = _common._import_pairs(pairs, bundle_dir, root)
        trust = _session.trust_folder(dest_cwd)
        if trust:
            created.append({"kind": "runtime_edit", "path": trust["path"], "record": trust})
        return created

    def _verify(self, pv, sid, t0, size0):
        frame = _common._screen(pv)
        b = self.blocked(pv, {})
        if b and b.kind in ("login", "trust", "picker", "bypass_confirm"):
            return b.kind + " dialog open"
        if "No conversation found" in frame:
            return "session not found"
        state = _common._json(paths.unit_state(pv.row.unit or pv.row.session), {}) or {}
        observed = self.session_id(pv, state)
        if observed != sid:
            return "different session id" if observed else "waiting for session record"
        rec = self._record(pv)
        if not rec and not state.get("hooks_disabled") and (state.get("source") != "resume" or (state.get("updated", 0) < t0)):
            return "waiting for resume hook"
        obs = self.observe(pv, state, {})
        return "" if b and b.kind == "permission" else (self.idle_reason(obs, pv) or ("draft in input" if obs.draft else ""))

    def _observed(self, argv):
        argv = argv[:argv.index("--")] if "--" in argv else argv
        mode = procs.arg_value(argv, "--permission-mode")
        permission = "unattended" if "--dangerously-skip-permissions" in argv or mode == "bypassPermissions" else ("auto" if mode == "auto" else "ask")
        return {"model": procs.arg_value(argv, "--model"), "effort": procs.arg_value(argv, "--effort"), "permission": permission}

    def _trust_folder(self, cwd):
        return _session.trust_folder(cwd)
