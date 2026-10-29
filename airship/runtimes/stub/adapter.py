"""Stub runtime adapter: honours every flag and hook with plain files (tests, `tour`; runtimes.md §15).

Runtime-specific behaviour stays behind the adapter contract.
"""

from __future__ import annotations

import json


import re
from typing import TYPE_CHECKING

from ...model import Blocked, LaunchPlan, LaunchSpec, Observation, PaneView, Unit
from ..base import ExecEvent, ModelInfo, RuntimeCaps, SessionRef, ToolCheck

if TYPE_CHECKING:
    from ...host.tmux import Server

import glob
import shlex
import sys
from pathlib import Path
from ... import errors, paths, store
from ...host import procs
from .. import base as _common
from ..claude.adapter import Claude as _Claude



class Stub(_Claude):
    """The `stub` runtime adapter (runtimes.md)."""

    name = "stub"
    caps = RuntimeCaps(file_references=True, image_references=True, interrupt=True, hooks=True, session_id_at_launch=True, refresh_mode="handoff", exec_mode=True, idle_resume=True, roster_source="native", custom_providers=True, provider_wire_apis=("chat", "responses"))
    min_version = "1"
    blocking_screens: dict[str, list[re.Pattern]] = _Claude.blocking_screens

    def usage(self, sessions: list[dict]) -> dict:
        fixture = store.read_json(paths.usage_fixture(), None)
        if fixture is not None:
            return fixture
        from ..claude.usage import _accounts
        return {"accounts": _accounts(sessions), "sessions": {}}

    def check(self, *, fresh: bool = False) -> ToolCheck:
        return ToolCheck(True, None, "1", self.min_version, True)

    def sign_in_status(self) -> bool | None:
        return store.read_json(paths.sign_in_file("stub-account"), {}).get("logged_in", False)

    def sign_in_plan(self) -> dict:
        program = (
            "import sys,time; sys.path.insert(0,sys.argv[2]); from airship import store; "
            "sys.stdout.write('https://example.invalid/sign-in\\nABCD-EFGH\\n'); sys.stdout.flush(); "
            "time.sleep(1); store.write_json(sys.argv[1],{'logged_in':True})"
        )
        package = paths.running_zipapp() or Path(__file__).resolve().parents[3]
        return {"argv": [sys.executable, "-c", program, str(paths.sign_in_file("stub-account")), str(package)],
                "env": {}, "manual_code": False}

    def sign_in_update(self, output: str) -> dict:
        update = {}
        if "https://example.invalid/sign-in\n" in output.replace("\r", ""):
            update["url"] = "https://example.invalid/sign-in"
        if "ABCD-EFGH" in output:
            update["device_code"] = "ABCD-EFGH"
        return update

    def sign_in_input(self, code: str) -> str:
        raise errors.refused("Enter the device code in your browser", "sign_in_unsupported")

    def detect(self, args: str) -> bool:
        try:
            argv = shlex.split(args)
        except ValueError:
            return False
        if not argv:
            return False
        first = Path(argv[0]).name
        if first.lower().startswith("python"):
            return (argv[1:3] == ["-m", "airship.runtimes.stub.tui"] or
                    argv[1:4] == ["-m", "airship", "_stub-tui"] or
                    len(argv) > 2 and Path(argv[1]).name in ("airship.pyz", "__main__.py") and argv[2] == "_stub-tui")
        return _common._detect("stub", args) or first in ("airship", "airship.pyz") and argv[1:2] == ["_stub-tui"]

    def probe(self) -> dict[str, bool]:
        return {"permission_modes": True, "permission_prompts": True, "effort_levels": True, "agents_json": False}

    def commands(self, cwd: str, *, refresh: bool = False) -> dict:
        return {"commands": [], "mid_message": False}

    def roster(self, *, refresh: bool = False) -> list[ModelInfo]:
        return [ModelInfo("stub-standard", "Stub standard", 200_000, 1_000_000, 0.95, self.efforts(None), "medium", sources=["roster"], window_source="roster"),
                ModelInfo("stub-assumed", "Stub assumed", 200_000, efforts=self.efforts(None), sources=["roster"], window_source="assumed")]

    def context_window(self, model: str | None) -> int | None:
        return super().context_window(model)

    def efforts(self, model: str | None) -> list[str]:
        return ["none", "minimal", "low", "medium", "high", "xhigh", "max"]

    def permission_argv(self, mode: str, unit_mode: str) -> list[str]:
        return super().permission_argv(mode, unit_mode)

    def launch(self, spec: LaunchSpec) -> LaunchPlan:
        return super().launch(spec)

    def resume(self, spec: LaunchSpec) -> LaunchPlan:
        return super().resume(spec)

    def parse_exec_line(self, line: str) -> ExecEvent | None:
        return super().parse_exec_line(line)

    def session_id(self, pv: PaneView, state: dict) -> str | None:
        return state.get("session_id") or (_common._json(paths.unit_dir(pv.row.unit or pv.row.session) / "stub-state.json", {}) or {}).get("session_id")

    def transcript(self, session_id: str, cwd: str) -> str | None:
        if not isinstance(session_id, str) or not session_id or Path(session_id).name != session_id or "\0" in session_id:
            return None
        for p in paths.unit_dir("stub").parent.glob("*/stub-session-" + glob.escape(session_id) + ".jsonl"):
            return str(p)
        return None

    def transcript_source(self, state: dict, cache: dict):
        sid = state.get("session_id")
        path = self.transcript(sid, state.get("dir") or "") if sid else None
        return (sid, path) if path else (None, None)

    def hook_settings(self, spec: LaunchSpec, hook_cmd: list[str]) -> dict | None:
        return super().hook_settings(spec, hook_cmd)

    def normalize_hook(self, event: str, payload: dict) -> tuple[str, dict]:
        return super().normalize_hook(event, payload)

    def hook_response(self, event: str, result: dict | None) -> dict | None:
        return super().hook_response(event, result)

    def observe(self, pv: PaneView, state: dict, cache: dict) -> Observation:
        native = _common._json(paths.unit_dir(pv.row.unit or pv.row.session) / "stub-state.json", {}) or {}
        merged = {**native, **state}
        if "state" not in merged:
            merged["state"] = "working" if native.get("status") == "busy" else native.get("status", "idle")
        obs = super().observe(pv, merged, cache)
        if native.get("draft"):
            obs.draft = native["draft"]
        return obs

    def blocked(self, pv: PaneView, state: dict) -> Blocked | None:
        return super().blocked(pv, state)

    def idle_reason(self, obs: Observation, pv: PaneView) -> str:
        return super().idle_reason(obs, pv)

    def ready_for_input(self, pv: PaneView, state: dict, obs: Observation) -> str:
        return super().ready_for_input(pv, state, obs)

    def ctx_tokens(self, transcript: str | None) -> int | None:
        return super().ctx_tokens(transcript)

    def refresh_text(self, request: str) -> str:
        return super().refresh_text(request)

    def clear_text(self) -> str:
        return super().clear_text()

    def attachment_text(self, text: str, attachments: list[dict]) -> str:
        lines = ['Read the attached host files.']
        for item in attachments:
            reference = '@' + json.dumps(item['host_path'], ensure_ascii=False)
            if item.get('line_start'):
                reference += f" (lines {item['line_start']}–{item['line_end']}, inclusive)"
            lines.append(reference)
        return text + ('\n\n' if text else '') + '\n'.join(lines)

    def send(self, server: "Server", pane: str, text: str) -> None:
        return super().send(server, pane, text)

    def submitted(self, server: "Server", pane: str, state: dict, t0: float) -> bool:
        unit = state.get("unit") or state.get("name")
        row = _common._pane(server, pane)
        unit = unit or _common._pane_state(row, pane).get("unit")
        fresh = _common._json(paths.unit_dir(unit) / "stub-state.json", {}) if unit else {}
        return (fresh or {}).get("submitted_at", 0) >= t0 and (fresh or {}).get("received", 0) > state.get("received", 0)

    def interrupt(self, server: "Server", pane: str) -> None:
        return super().interrupt(server, pane)

    def session_ref(self, unit: Unit, pv: PaneView | None) -> SessionRef:
        sid = self.session_id(pv, {"session_id": unit.session_id}) if pv else unit.session_id
        path = self.transcript(sid, unit.dir) if sid else None
        files = [path] if path else []
        return SessionRef(sid, files, sum(Path(f).stat().st_size for f in files), _common._holders(files), "1")

    def session_quiescent(self, ref: SessionRef) -> str:
        return "session is held open" if any(procs.pid_alive(pid) for pid in ref.open_by) or _common._holders(ref.files) else _common._stable(ref.files)

    def export_session(self, ref: SessionRef, out_dir: str) -> dict:
        return _common._export(self, ref, out_dir, paths.unit_dir("stub").parent)

    def import_session(self, blob: dict, bundle_dir: str, dest_cwd: str) -> list[dict]:
        pairs = []
        for entry in blob.get("files", []):
            rel = _common._relative(entry)
            if len(rel.parts) != 2 or not rel.name.startswith("stub-session-"):
                raise errors.refused("invalid stub session path", "preflight_failed")
            target = paths.unit_dir(rel.parts[0]) / rel.name
            pairs.append((Path(bundle_dir) / rel, target))
        return _common._import_pairs(pairs, bundle_dir, paths.unit_dir("stub").parent)

    def carry_strategy(self, ref: SessionRef, dest_facts: dict) -> tuple[str, str]:
        return super().carry_strategy(ref, dest_facts)

    def verify_resumed(self, pv: PaneView, session_id: str, t0: float, size0: int) -> str:
        state = _common._json(paths.unit_dir(pv.row.unit or pv.row.session) / "stub-state.json", {}) or {}
        if state.get("session_id") != session_id:
            return "waiting for resumed stub session"
        obs = self.observe(pv, {}, {})
        return self.idle_reason(obs, pv) or ("draft in input" if obs.draft else "")

    def verify_session_files(self, blob: dict, dest_cwd: str) -> str:
        mapped = [(entry, paths.unit_dir(_common._relative(entry).parts[0]) / _common._relative(entry).name) for entry in blob.get("files", [])]
        return _common._verified_files(blob, mapped)

    def last_step(self, transcript: str | None) -> str:
        return super().last_step(transcript)

    def parse_observed(self, argv: list[str]) -> dict:
        return super().parse_observed(argv)

    def _plan(self, spec, resuming):
        plan = super()._plan(spec, resuming)
        plan.argv = [*paths.self_argv(), "_stub-tui", *plan.argv[1:]]
        if spec.provider:
            plan.secret_env = {"AIRSHIP_PROVIDER_KEY": spec.provider["id"]}
        plan.env["AIRSHIP_TEST"] = "1"  # Also enables the stub's native hook subprocesses.
        return plan

    def _record(self, pv):
        return {}

    def _trust_folder(self, cwd):
        return {}
