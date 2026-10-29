"""The JSON envelope and event lines (cli.md §2).

JSON mode: stdout carries exactly one envelope, preceded by event lines for streaming commands.
Text mode: the human rendering on stdout; warnings and errors on stderr.
"""

from __future__ import annotations

import json
import sys
from typing import Any, Callable, TextIO

from .. import SCHEMA, secrets
from ..errors import AirshipError
from ..model import Envelope

Renderer = Callable[[Any], str]


def ok(command: str, host: str, data: Any, warnings: list[dict] | None = None) -> Envelope:
    return Envelope(command=command, host=host, ok=True, data=secrets.redact(data),
                    warnings=secrets.redact(list(warnings or [])))


def fail(command: str, host: str, err: AirshipError, warnings: list[dict] | None = None,
         data: Any = None) -> Envelope:
    """Failure envelope. `data` defaults to the error's partial data (cli.md §2.3)."""
    return Envelope(command=command, host=host, ok=False, error=secrets.redact(err.to_json()),
                    data=secrets.redact(err.data if data is None else data), warnings=secrets.redact(list(warnings or [])))


def event(command: str, host: str, ev: dict) -> dict[str, Any]:
    """One streaming event line (no `ok`)."""
    return {"schema": SCHEMA, "command": command, "host": host, "event": secrets.redact(ev)}


def dumps(obj: Any) -> str:
    return json.dumps(secrets.redact(obj), ensure_ascii=False, separators=(",", ":"), default=str)


def write_event(line: dict, json_mode: bool, *, out: TextIO | None = None,
                err: TextIO | None = None) -> None:
    out = out or sys.stdout
    err = err or sys.stderr
    if json_mode:
        out.write(dumps(line) + "\n")
        out.flush()
    else:
        ev = line.get("event", {})
        msg = ev.get("msg") or ev.get("type") or ""
        prefix = ev.get("phase") or ev.get("type") or "event"
        err.write(f"{prefix}: {msg}\n" if msg != prefix else f"{prefix}\n")
        err.flush()


def write(env: Envelope, json_mode: bool, renderer: Renderer | None = None, *,
          out: TextIO | None = None, err: TextIO | None = None, quiet: bool = False) -> None:
    """Print one envelope: JSON on stdout, or text (data on stdout, problems on stderr)."""
    out = out or sys.stdout
    err = err or sys.stderr
    if json_mode:
        out.write(dumps(env.to_json()) + "\n")
        out.flush()
        return
    if not quiet:
        for w in env.warnings:
            line = f"warning: {w.get('message', '')}"
            if w.get("hint"):
                line += f" ({w['hint']})"
            err.write(line + "\n")
    if env.ok:
        text = renderer(env.data) if renderer else ""
        if text:
            out.write(text if text.endswith("\n") else text + "\n")
    else:
        e = env.error or {}
        err.write(f"error: {e.get('message', '')} [{e.get('code', '')}]\n")
        if e.get("hint"):
            err.write(f"  hint: {e['hint']}\n")
    out.flush()
    err.flush()
