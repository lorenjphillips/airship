"""Scripted fake TUI and CLI emulators. No network or model calls are made."""
from __future__ import annotations

import argparse
from datetime import datetime, timezone
import json
import os
import select
import shlex
import subprocess
import sys
import termios
import time
import tty
import uuid
from pathlib import Path
from typing import TYPE_CHECKING

from ... import paths, store, util
from .. import base as _common
from ..claude import session as _claude
from ..codex import session as _codex

if TYPE_CHECKING:
    from ...context import Ctx



def _args(argv):
    values, positional = {}, []
    flags = {"--emulate", "--session-id", "--resume", "--settings", "--append-system-prompt-file", "--add-dir", "--plugin-dir", "--model", "-m", "--effort", "-n", "--permission-mode", "--permission-prompts", "--output-format", "-o", "--output-last-message", "-C", "--cd", "-c", "--config", "-s", "--sandbox", "-a", "--ask-for-approval"}
    i = 0
    while i < len(argv):
        a = argv[i]
        if a == "--":
            positional.extend(argv[i + 1:])
            break
        if a in flags and i + 1 < len(argv):
            values.setdefault(a, []).append(argv[i + 1])
            i += 2
        elif a in ("--allowedTools", "--disallowedTools"):
            i += 1
            while i < len(argv) and not argv[i].startswith("-") and (argv[i] in ("Read", "Glob", "Grep", "Edit", "Write", "NotebookEdit") or argv[i].startswith("Bash(")):
                i += 1
        elif a.startswith("--") and "=" in a:
            k, v = a.split("=", 1)
            values.setdefault(k, []).append(v)
            i += 1
        elif a in ("exec", "resume"):
            values[a] = ["1"]
            i += 1
        elif a.startswith("-") and a != "-":
            values[a] = ["1"]
            i += 1
        else:
            positional.append(a)
            i += 1
    return values, positional


class _TUI:
    def __init__(self, argv):
        self.argv = argv
        self.flags, self.positional = _args(argv)
        self.emulate = self._value("--emulate") or "stub"
        self.exec = "exec" in self.flags or "-p" in self.flags
        self.resume = self._value("--resume")
        if "resume" in self.flags and self.positional:
            self.resume = self.positional.pop(0)
        self.sid = self.resume or self._value("--session-id") or str(uuid.uuid4())
        unit = os.getenv("AIRSHIP_UNIT") or self._value("-n") or "stub"
        self.directory = paths.unit_dir(unit)
        self.directory.mkdir(parents=True, exist_ok=True)
        self.cwd = self._value("-C") or self._value("--cd") or os.getcwd()
        self.settings = _common._json(self._value("--settings"), {}) or {} if self._value("--settings") else {}
        self.state = {"status": "idle", "received": 0, "session_id": self.sid, "tokens": 0, "last_message": "", "draft": ""}
        self.dialog = None
        self.selected = 1
        self.nosubmit = False
        self.exit_code = None
        self.held = []
        self.children = []
        self.path = self.directory / ("stub-session-" + self.sid + ".jsonl")
        self.record = None
        if self.emulate == "claude":
            self.path = _claude._root() / "projects" / _claude.project_key(self.cwd) / (self.sid + ".jsonl")
            self.record = _claude._root() / "sessions" / (str(os.getpid()) + ".json")
        elif self.emulate == "codex":
            existing = _codex.rollout_path(self.sid) if self.resume else None
            stamp = time.strftime("%Y/%m/%d")
            self.path = Path(existing) if existing else _codex._root() / "sessions" / stamp / ("rollout-" + time.strftime("%Y-%m-%dT%H-%M-%S") + "-" + self.sid + ".jsonl")
            if os.getenv("AIRSHIP_STUB_ZST") == "1" and not existing:
                self.path = Path(str(self.path) + ".zst")
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self.path.touch(exist_ok=True)
        if self.emulate == "codex":
            self.held.append(self.path.open("ab"))
            if not self.path.stat().st_size:
                self._event("session_meta", {"id": self.sid, "cwd": os.path.realpath(self.cwd), "source": "cli"})
            store.append_jsonl(_codex._root() / "session_index.jsonl", {"id": self.sid, "thread_name": unit})
        store.write_json(self.directory / "stub-argv.json", argv)
        self._save()

    def _value(self, key):
        return (self.flags.get(key) or [None])[-1]

    def _save(self):
        store.write_json(self.directory / "stub-state.json", self.state)
        if self.record:
            record = {"pid": os.getpid(), "sessionId": self.sid, "cwd": self.cwd,
                      "status": self.state["status"], "statusUpdatedAt": int(time.time() * 1000)}
            if os.getenv("TMUX_PANE"):
                record["tmux"] = {"pane": os.environ["TMUX_PANE"]}
            if self.dialog:
                record["waitingFor"] = self.dialog
            store.write_json(self.record, record)

    def _event(self, kind, payload):
        store.append_jsonl(self.path, {"timestamp": datetime.now(timezone.utc).isoformat(timespec="microseconds").replace("+00:00", "Z"), "type": kind, "payload": payload})

    def _hook(self, event, **extra):
        payload = {"session_id": self.sid, "transcript_path": str(self.path), "cwd": self.cwd, **extra}
        result = None
        for group in (self.settings.get("hooks") or {}).get(event, []):
            for hook in group.get("hooks", []):
                if hook.get("type") != "command":
                    continue
                try:
                    p = subprocess.run(hook["command"], shell=True, input=json.dumps(payload), text=True,
                                       stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=hook.get("timeout", 10))
                    if p.stdout.strip():
                        value = json.loads(p.stdout)
                        if isinstance(value, dict):
                            result = value
                except (OSError, ValueError, subprocess.TimeoutExpired):
                    continue
        if event == "SessionStart" and result:
            context = (result.get("hookSpecificOutput") or {}).get("additionalContext")
            if context:
                store.append_jsonl(self.directory / "stub-received.jsonl",
                                   {"text": context, "via": "hook_session_start"})
        return result

    def _draw(self):
        if self.exec:
            return
        lines = []
        if self.state.get("last_message"):
            lines.append(("• " if self.emulate == "codex" else "● ") + self.state["last_message"])
        if self.dialog:
            questions = {"permission": "Allow this command?", "question": "Which option should I use?", "trust": "Trust this folder?",
                         "login": "Sign in with ChatGPT" if self.emulate == "codex" else "Not logged in · /login", "bypass_confirm": "Enable bypass permissions?"}
            choices = ["Trust and continue", "Quit"] if self.emulate == "codex" and self.dialog == "trust" else ["Yes, proceed", "No, cancel"]
            cursor = "›" if self.emulate == "codex" else "❯"
            lines += [questions.get(self.dialog, "Continue?")]
            lines += [(cursor if self.selected == i else " ") + f" {i}. {label}" for i, label in enumerate(choices, 1)]
            lines += ["enter continue · esc quit" if self.emulate == "codex" else "Enter to confirm · Esc to cancel"]
            if self.dialog == "question":
                lines.append("↑/↓ to navigate questions · Type your answer")
        elif self.state["status"] == "busy":
            lines.append("Working · esc to interrupt")
        else:
            lines.append("❯ " + (self.state["draft"] or "\x1b[2mType a message\x1b[0m"))
        sys.stdout.write("\x1b[?2004h\x1b[2J\x1b[H" + "\r\n".join(lines) + "\r\n")
        sys.stdout.flush()

    def _busy(self, duration):
        end = time.monotonic() + duration
        while time.monotonic() < end:
            wait = min(0.05, end - time.monotonic())
            if sys.stdin.isatty() and select.select([sys.stdin], [], [], wait)[0]:
                key = os.read(sys.stdin.fileno(), 1)
                if key in (b"\x1b", b"\x03"):
                    if self.emulate == "codex":
                        self._event("event_msg", {"type": "turn_aborted"})
                    break
            else:
                time.sleep(wait)

    def _emit(self, data):
        if self.exec:
            sys.stdout.write(json.dumps(data, ensure_ascii=False) + "\n")
            sys.stdout.flush()

    def _turn(self, prompt, continuation=False):
        self.state["status"] = "busy"
        if not continuation or "[answer " in prompt:
            self.state["received"] += 1
            self.state["submitted_at"] = time.time()
            store.append_jsonl(self.directory / "stub-received.jsonl", {"text": prompt})
        self.state["draft"] = ""
        self._save()
        self._hook("UserPromptSubmit", prompt=prompt)
        if self.emulate == "codex":
            self._event("event_msg", {"type": "task_started"})
        self._draw()
        if prompt == "/clear":
            self._hook("SessionEnd", reason="clear")
            self.state["tokens"] = 0
            self._hook("SessionStart", source="clear")
        elif prompt == "/compact":
            self._hook("PreCompact", trigger="manual")
            self.state["tokens"] = 0
        for line in prompt.splitlines():
            command, _, arg = line.partition(" ")
            if command == "@busy":
                try:
                    self._busy(max(0, float(arg)))
                except ValueError:
                    pass
            elif command == "@reply":
                self.state["last_message"] = arg
            elif command == "@usage":
                try:
                    payload = {**json.loads(arg), "session_id": self.sid}
                    statusline = self.settings.get("statusLine") or {}
                    if statusline.get("type") == "command":
                        subprocess.run(statusline["command"], shell=True, input=json.dumps(payload), text=True,
                                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10)
                except (OSError, ValueError, TypeError, subprocess.TimeoutExpired):
                    pass
            elif command == "@tokens":
                try:
                    self.state["tokens"] = int(arg)
                except ValueError:
                    pass
            elif command == "@handoff":
                store.write_text(self.directory / "handoff.md", self.state["last_message"] or "Continue the current task.")
            elif command == "@draft":
                self.state["draft"] = arg
            elif command == "@nosubmit":
                self.nosubmit = True
            elif command == "@dialog":
                self.dialog = arg.strip()
                self.selected = 1
                self.state["status"] = "waiting"
                self._hook("Notification", notification_type="permission_prompt" if self.dialog == "permission" else self.dialog, message="Waiting for " + self.dialog)
            elif command == "@hold":
                self.held.append(self.path.open("ab"))
            elif command == "@spawn" and arg:
                self.children.append(subprocess.Popen(shlex.split(arg), stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
            elif command in ("@ask", "@lane"):
                binary = [os.environ["AIRSHIP_BIN"]] if os.getenv("AIRSHIP_BIN") else paths.self_argv()
                if command == "@ask":
                    question, _, rec = arg.partition("|")
                    args = ["ask", "--question", question.strip(), "--rec", rec.strip()]
                else:
                    tokens = shlex.split(arg)
                    cfg = _common._json(paths.config_file(), {}) or {}
                    framework = os.getenv("AIRSHIP_FRAMEWORK") or cfg.get("framework")
                    if framework == "none" and tokens and tokens[0] != "run":
                        args = ["lane", "run", tokens[0], "--", *tokens[1:]]
                    else:
                        args = ["lane", *tokens]
                util.run([*binary, *args], timeout=15)
            elif command == "@exit":
                try:
                    self.exit_code = int(arg)
                except ValueError:
                    self.exit_code = 1
        last = self.state["last_message"]
        if self.emulate == "codex":
            self._event("event_msg", {"type": "token_count", "info": {"last_token_usage": {"input_tokens": self.state["tokens"]}}})
            self._event("event_msg", {"type": "task_complete", "last_agent_message": last})
            self._emit({"type": "item.completed", "item": {"type": "agent_message", "text": last}})
            self._emit({"type": "turn.completed", "usage": {"input_tokens": self.state["tokens"]}})
        else:
            record = {"type": "assistant", "message": {"content": [{"type": "text", "text": last}], "usage": {"input_tokens": self.state["tokens"]}}}
            store.append_jsonl(self.path, record)
            self._emit({**record, "session_id": self.sid})
            self._emit({"type": "result", "session_id": self.sid, "result": last, "usage": {"input_tokens": self.state["tokens"]}})
        if not self.dialog:
            self.state["status"] = "idle"
        self._save()
        response = self._hook("Stop", last_assistant_message=last)
        self._draw()
        if response and response.get("decision") == "block":
            reason = response.get("reason", "")
            if not continuation or "[answer " in reason:
                self._turn(reason, continuation=True)

    def _run(self):
        if self.exec:
            self._emit({"type": "thread.started", "thread_id": self.sid} if self.emulate == "codex" else {"type": "system", "subtype": "init", "session_id": self.sid})
        self._hook("SessionStart", source="resume" if self.resume else "startup")
        initial = self.positional[-1] if self.positional and self.positional[-1] != "-" else None
        if self.exec:
            self._turn(initial if initial is not None else sys.stdin.read())
            output = self._value("-o") or self._value("--output-last-message")
            if output:
                store.write_text(output, self.state["last_message"])
            return self.exit_code or 0
        saved = termios.tcgetattr(sys.stdin.fileno()) if sys.stdin.isatty() else None
        try:
            if saved:
                tty.setraw(sys.stdin.fileno())
            if initial is not None:
                self._turn(initial)
            self._draw()
            pending = b""
            escape = b""
            pasted = False
            while self.exit_code is None:
                chunk = os.read(sys.stdin.fileno(), 1)
                if not chunk:
                    break
                if chunk == b"\x1b" or escape:
                    escape += chunk
                    if escape in (b"\x1b[200~", b"\x1b[201~"):
                        pasted = escape == b"\x1b[200~"
                        escape = b""
                    elif escape in (b"\x1b[A", b"\x1b[B"):
                        if self.dialog:
                            self.selected = min(2, max(1, self.selected + (1 if escape.endswith(b"B") else -1)))
                            self._draw()
                        escape = b""
                    elif not any(seq.startswith(escape) for seq in (b"\x1b[200~", b"\x1b[201~", b"\x1b[A", b"\x1b[B")):
                        escape = b""
                    continue
                if self.dialog and (chunk in (b"\r", b"\n") or self.emulate != "codex" and chunk in b"123456789"):
                    choice = int(chunk) if chunk in b"123456789" else self.selected
                    self.state["choices"] = [*self.state.get("choices", []), {"kind": self.dialog, "choice": choice}]
                    self.dialog = None
                    self.state["status"] = "idle"
                    self._save()
                    self._hook("Stop", last_assistant_message=self.state["last_message"])
                    self._draw()
                    continue
                if not pasted and chunk in (b"\r", b"\n"):
                    if self.nosubmit:
                        self.nosubmit = False
                        self.state["draft"] = pending.decode("utf-8", "replace")
                        self._save()
                        self._draw()
                        continue
                    text = pending.decode("utf-8", "replace")
                    pending = b""
                    self._turn(text)
                elif not pasted and chunk == b"\x03":
                    break
                elif not pasted and chunk in (b"\x7f", b"\x08"):
                    pending = pending[:-1]
                else:
                    pending += chunk
                    self.state["draft"] = pending.decode("utf-8", "replace")
                    if not pasted:
                        self._save()
        finally:
            if saved:
                termios.tcsetattr(sys.stdin.fileno(), termios.TCSADRAIN, saved)
        return self.exit_code or 0

    def _close(self):
        self._hook("SessionEnd", reason="exit")
        if self.record:
            self.record.unlink(missing_ok=True)
        for f in self.held:
            f.close()
        for child in self.children:
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()


def main(argv: list[str]) -> int:
    if "--version" in argv:
        sys.stdout.write("1.0.0\n")
        return 0
    if "--help" in argv:
        sys.stdout.write('--permission-mode (acceptEdits, dontAsk, auto) --permission-prompts --effort (low, medium, high, xhigh, max) --approve-for-me\n')
        return 0
    app = _TUI(argv)
    try:
        return app._run()
    finally:
        app._close()


def cmd_stub_tui(ctx: Ctx, a: argparse.Namespace) -> dict:
    argv = list(getattr(a, "argv", None) or getattr(a, "extra", []) or [])
    if getattr(a, "emulate", None):
        argv = ["--emulate", a.emulate, *argv]
    return {"exit": main(argv)}


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
