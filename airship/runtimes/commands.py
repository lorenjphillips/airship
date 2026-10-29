"""Bounded metadata-only runtime control exchanges and command normalization."""
from __future__ import annotations

import contextlib
import hashlib
import json
import os
import re
import selectors
import signal
import subprocess
import time

from .. import errors, paths, store, util


def _exchange(argv, cwd, requests):
    """Exchange control messages only; never send a user prompt or start a turn."""
    deadline = time.monotonic() + 12
    try:
        process = subprocess.Popen(argv, cwd=cwd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                   stderr=subprocess.DEVNULL, start_new_session=True)
    except OSError:
        raise errors.not_found("Runtime command discovery is unavailable", "runtime_not_installed",
                               hint="Check the runtime installation on this host, then retry.") from None
    try:
        with selectors.DefaultSelector() as selector:
            selector.register(process.stdout, selectors.EVENT_READ)
            buffer = b""
            total = 0
            replies = []
            for request, matches in requests:
                process.stdin.write((json.dumps(request) + "\n").encode())
                process.stdin.flush()
                if matches is None:
                    continue
                while True:
                    if time.monotonic() >= deadline:
                        raise TimeoutError
                    if b"\n" in buffer:
                        line, buffer = buffer.split(b"\n", 1)
                        try:
                            reply = json.loads(line)
                        except ValueError:
                            continue
                        if isinstance(reply, dict) and matches(reply):
                            replies.append(reply)
                            break
                        continue
                    remaining = deadline - time.monotonic()
                    if remaining <= 0 or not selector.select(remaining):
                        raise TimeoutError
                    chunk = os.read(process.stdout.fileno(), 65536)
                    total += len(chunk)
                    if not chunk or total > 8 * 1024 * 1024:
                        raise ValueError
                    buffer += chunk
            return replies
    except (OSError, ValueError, TimeoutError):
        raise errors.not_ready("Could not list runtime commands", "timeout",
                               hint="Check the runtime on this host and retry unit-commands --refresh. Open Terminal for its native menu.") from None
    finally:
        with contextlib.suppress(OSError):
            os.killpg(process.pid, signal.SIGTERM)
        try:
            process.wait(timeout=1)
        except subprocess.TimeoutExpired:
            pass
        finally:
            # The leader may exit on TERM while descendants ignore it. Reap the
            # entire private group even when waiting for the leader succeeded.
            with contextlib.suppress(OSError):
                os.killpg(process.pid, signal.SIGKILL)
        if process.poll() is None:
            with contextlib.suppress(ProcessLookupError):
                process.kill()
            process.wait()
        process.stdin.close()
        process.stdout.close()


def _entry(name, description="", hint="", source="built-in", group="builtin", behavior="send", invocation=None):
    if not isinstance(name, str) or not re.fullmatch(r"[\w:.$-]+", name) or len(name) > 200:
        return None
    return {"name": name, "description": util.one_line(str(description or ""), 500),
            "argument_hint": util.one_line(str(hint or ""), 300), "source": source,
            "group": group, "behavior": behavior, "invocation": invocation or "/" + name}


def _metadata(path):
    """Read only a bounded frontmatter header; never evaluate shell substitutions."""
    try:
        with path.open(encoding="utf-8") as stream:
            text = stream.read(16384)
    except (OSError, UnicodeError):
        return {}
    lines = text.splitlines()
    result = {}
    if not lines or lines[0].strip() != "---":
        return result
    key = None
    for line in lines[1:]:
        if line.strip() == "---":
            break
        if line.startswith((" ", "\t")) and key:
            result[key] += " " + line.strip()
        elif ":" in line:
            key, value = line.split(":", 1)
            key = key.strip()
            result[key] = value.strip().strip("\"'")
            if result[key] in ("|", ">", "|-", ">-"):
                result[key] = ""
    return result


def _files(root, source, *, skills=True, prefix=""):
    if not root.is_dir():
        return []
    out = []
    for path in sorted(root.glob("*/SKILL.md") if skills else root.rglob("*.md")):
        if not path.is_file():
            continue
        data = _metadata(path)
        if data.get("user-invocable", "true").lower() == "false":
            continue
        name = data.get("name") or (path.parent.name if skills else str(path.relative_to(root).with_suffix("")).replace(os.sep, ":"))
        row = _entry(prefix + name, data.get("description"), data.get("argument-hint"), source,
                     "skill" if skills else "custom")
        if row:
            out.append(row)
    return out


def _cached(runtime, cwd, refresh, load):
    key = hashlib.sha256((runtime + "\0" + cwd).encode()).hexdigest()[:24]
    path = paths.command_cache(key)
    try:
        cached = store.read_json(path, {})
    except (OSError, ValueError):
        cached = {}
    if (not refresh and isinstance(cached, dict) and cached.get("cwd") == cwd
            and isinstance(cached.get("at"), (int, float)) and isinstance(cached.get("data"), dict)
            and 0 <= util.now() - cached["at"] < 30):
        return cached["data"]
    data = load()
    # Do not cache a failed discovery or let an old cwd/runtime result leak into a new one.
    store.write_json(path, {"cwd": cwd, "at": util.now(), "data": data})
    return data
