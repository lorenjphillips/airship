"""FakeRuntime: a scripted runtime adapter that satisfies `airship.runtimes.base.Runtime`."""

from __future__ import annotations

import json
import re

from airship import util
from airship.model import Blocked, LaunchPlan, LaunchSpec, Observation, PaneView, Unit
from airship.runtimes.base import ExecEvent, ModelInfo, RuntimeCaps, SessionRef, ToolCheck

_STRICT = {"ask": 0, "auto": 1, "unattended": 2}
_FLAGS = {"ask": ["--permission", "ask"], "auto": ["--permission", "auto"],
          "unattended": ["--permission", "unattended"]}


class FakeRuntime:
    name = "fake"
    caps = RuntimeCaps(hooks=True, session_id_at_launch=True, refresh_mode="handoff",
                       exec_mode=True, idle_resume=True, roster_source="native")
    min_version = "0"
    blocking_screens: dict[str, list[re.Pattern]] = {
        "login": [re.compile(r"Please log in")],
        "permission": [re.compile(r"Do you want to proceed\?")],
    }

    def __init__(self, models: list[ModelInfo] | None = None) -> None:
        self.models = models if models is not None else [
            ModelInfo(id="stub-small", window=200_000, efforts=["low", "medium", "high"],
                      sources=["roster"], window_source="roster"),
            ModelInfo(id="stub-large", window=1_000_000, efforts=["low", "medium", "high", "max"],
                      sources=["roster"], window_source="roster"),
        ]
        self.launched: list[LaunchSpec] = []
        self.missing_transcripts: set[str] = set()

    def usage(self, sessions: list[dict]) -> dict:
        return {"accounts": [], "sessions": {}}

    # discovery and tools
    def check(self, *, fresh: bool = False) -> ToolCheck:
        return ToolCheck(installed=True, path="/fake/bin/fake-agent", version="1.0.0",
                         min_version=self.min_version, logged_in=True)

    def sign_in_status(self) -> bool | None:
        return True

    def sign_in_plan(self) -> dict:
        return {"argv": ["fake-agent", "login"], "env": {}, "manual_code": False}

    def sign_in_update(self, output: str) -> dict:
        return {}

    def sign_in_input(self, code: str) -> str:
        return code + "\n"

    def detect(self, args: str) -> bool:
        return "fake-agent" in args

    def probe(self) -> dict[str, bool]:
        return {"auto": True}

    def roster(self, *, refresh: bool = False) -> list[ModelInfo]:
        return list(self.models)

    def commands(self, cwd: str, *, refresh: bool = False) -> dict:
        return {"commands": [], "mid_message": False}

    def context_window(self, model: str | None) -> int | None:
        m = next((x for x in self.models if x.id == model), None)
        return m.window if m else None

    def observed_window(self, state: dict) -> int | None:
        snapshot = state.get("context_snapshot") or {}
        window = snapshot.get("window")
        return window if state.get("session_id") and snapshot.get("session_id") == state["session_id"] and type(window) is int and window > 0 else None

    def efforts(self, model: str | None) -> list[str]:
        m = next((x for x in self.models if x.id == model), None)
        return list(m.efforts) if m else []

    # launch
    def permission_argv(self, mode: str, unit_mode: str) -> list[str]:
        eff = unit_mode if _STRICT.get(unit_mode, 0) < _STRICT.get(mode, 0) else mode
        return list(_FLAGS[eff])

    def _argv(self, spec: LaunchSpec) -> list[str]:
        argv = ["fake-agent", *self.permission_argv(spec.permission, spec.permission)]
        if spec.model:
            argv += ["--model", spec.model]
        if spec.effort:
            argv += ["--effort", spec.effort]
        return argv

    def launch(self, spec: LaunchSpec) -> LaunchPlan:
        self.launched.append(spec)
        argv = self._argv(spec) + (["--session-id", spec.session_id] if spec.session_id else [])
        if spec.prompt:
            argv.append(spec.prompt)
        return LaunchPlan(argv=argv, env=dict(spec.env), session_id=spec.session_id,
                          secret_env={"AIRSHIP_PROVIDER_KEY": spec.provider["id"]} if spec.provider else {})

    def resume(self, spec: LaunchSpec) -> LaunchPlan:
        self.launched.append(spec)
        return LaunchPlan(argv=self._argv(spec) + ["--resume", spec.resume_id or ""],
                          env=dict(spec.env), session_id=spec.resume_id,
                          secret_env={"AIRSHIP_PROVIDER_KEY": spec.provider["id"]} if spec.provider else {})

    def parse_exec_line(self, line: str) -> ExecEvent | None:
        try:
            d = json.loads(line)
        except ValueError:
            return None
        return ExecEvent(session_id=d.get("session_id"), kind=d.get("kind", "message"),
                         text=d.get("text", ""), tokens=d.get("tokens"))

    # sessions
    def session_id(self, pv: PaneView, state: dict) -> str | None:
        return state.get("session_id")

    def transcript(self, session_id: str, cwd: str) -> str | None:
        return None if session_id in self.missing_transcripts else "fake-transcript"

    # hooks
    def transcript_source(self, state: dict, cache: dict):
        return None, None

    def transcript_parser(self, session_id: str):
        from airship.runtimes.claude.transcript import ClaudeParser
        return ClaudeParser(session_id)

    def statusline(self, payload: bytes, *, unit: str | None, launch_id: str | None, command: str | None) -> util.Proc:
        return util.Proc(0, "", "")

    def hook_settings(self, spec: LaunchSpec, hook_cmd: list[str]) -> dict | None:
        return {"hooks": {"Stop": [{"command": hook_cmd}]}}

    def normalize_hook(self, event: str, payload: dict) -> tuple[str, dict]:
        return event, dict(payload)

    def hook_response(self, event: str, result: dict | None) -> dict | None:
        return result

    # activity, gate, context
    def observe(self, pv: PaneView, state: dict, cache: dict) -> Observation:
        screen = pv.screen()
        blocked = self.blocked(pv, state)
        if blocked is not None:
            return Observation(activity="needs_you", reason=blocked.kind, blocked=blocked)
        if "esc to interrupt" in screen:
            return Observation(activity="working", reason="busy", turn_active=True)
        draft = ""
        for line in screen.splitlines():
            if line.startswith("> ") and line[2:].strip():
                draft = line[2:].strip()
        if not screen.strip():
            return Observation(activity="unknown", reason="nothing readable")
        return Observation(activity="idle", draft=draft, turn_active=False,
                           session_id=state.get("session_id"))

    def blocked(self, pv: PaneView, state: dict) -> Blocked | None:
        screen = pv.screen()
        for kind, pats in self.blocking_screens.items():
            if any(p.search(screen) for p in pats):
                options = re.findall(r"^\s*\d+\.\s*(.+)$", screen, flags=re.M)
                return Blocked(kind=kind, text=screen.strip().splitlines()[-1], options=options,
                               fingerprint=f"{kind}:{len(screen)}", source="screen")
        return None

    def dialog_key(self, pv: PaneView, choice: int) -> str | None:
        return "Enter"

    def idle_reason(self, obs: Observation, pv: PaneView) -> str:
        return "" if obs.activity == "idle" else obs.activity

    def ready_for_input(self, pv: PaneView, state: dict, obs: Observation) -> str:
        reason = self.idle_reason(obs, pv)
        if reason:
            return reason
        return "draft_in_input" if obs.draft else ""

    def ctx_tokens(self, transcript: str | None) -> int | None:
        return None

    # refresh and delivery
    def refresh_text(self, request: str) -> str:
        return request

    def clear_text(self) -> str:
        return "/clear"

    def attachment_text(self, text: str, attachments: list[dict]) -> str:
        return text + '\n\n' + '\n'.join('@' + json.dumps(a['host_path']) for a in attachments)

    def send(self, server, pane: str, text: str) -> None:
        server.send_text(pane, text)

    def submitted(self, server, pane: str, state: dict, t0: float) -> bool:
        return True

    def interrupt(self, server, pane: str) -> None:
        server.send_key(pane, "Escape")

    # moves and adopt
    def session_ref(self, unit: Unit, pv: PaneView | None) -> SessionRef:
        return SessionRef(id=unit.session_id)

    def session_quiescent(self, ref: SessionRef) -> str:
        return ""

    def export_session(self, ref: SessionRef, out_dir: str) -> dict:
        return {"runtime": self.name, "id": ref.id, "files": []}

    def import_session(self, blob: dict, bundle_dir: str, dest_cwd: str) -> list[dict]:
        return []

    def carry_strategy(self, ref: SessionRef, dest_facts: dict) -> tuple[str, str]:
        return ("resume", "session present") if ref.id else ("fresh", "no session yet")

    def verify_resumed(self, pv: PaneView, session_id: str, t0: float, size0: int) -> str:
        return ""

    def verify_session_files(self, blob: dict, dest_cwd: str) -> str:
        return ""

    def last_step(self, transcript: str | None) -> str:
        return ""

    def parse_observed(self, argv: list[str]) -> dict:
        out = {"model": None, "effort": None, "permission": None}
        for flag, key in (("--model", "model"), ("--effort", "effort"),
                          ("--permission", "permission")):
            if flag in argv and argv.index(flag) + 1 < len(argv):
                out[key] = argv[argv.index(flag) + 1]
        return out
