"""Runtime registry: `get(name)`, `names()`, `detect(args)` (runtimes.md §1).

v1 ships `claude` and `codex`, plus the internal `stub` runtime, available only with
`AIRSHIP_TEST=1` (or for `tour`). Tests may `register()` a fake runtime.
"""

from __future__ import annotations

import importlib
import os
from typing import Callable

from .. import errors
from .base import Runtime, Unsupported as _Unsupported

# name -> "module:Class"; adapters are imported lazily so a broken adapter can't break the CLI.
BUILTIN: dict[str, str] = {
    "claude": "airship.runtimes.claude.adapter:Claude",
    "codex": "airship.runtimes.codex.adapter:Codex",
    "stub": "airship.runtimes.stub.adapter:Stub",
}
PUBLIC: tuple[str, ...] = ("claude", "codex")
INTERNAL: tuple[str, ...] = ("stub",)

_extra: dict[str, Callable[[], Runtime]] = {}
_instances: dict[str, Runtime] = {}


def stub_enabled() -> bool:
    return os.environ.get("AIRSHIP_TEST") == "1"


def names(include_stub: bool = False) -> list[str]:
    """Runtime names in display order: `["claude", "codex"]` (+ `stub` when asked)."""
    out = list(PUBLIC)
    if include_stub:
        out += list(INTERNAL)
    out += [n for n in _extra if n not in out]
    return out


def register(name: str, factory: Callable[[], Runtime]) -> None:
    """Register an extra runtime (tests). Replaces a previous registration of `name`."""
    _extra[name] = factory
    _instances.pop(name, None)


def unregister(name: str) -> None:
    _extra.pop(name, None)
    _instances.pop(name, None)


def get(name: str) -> Runtime:
    """The adapter instance for `name`. Unknown name: usage `invalid_value`."""
    if name in _instances:
        return _instances[name]
    if name in _extra:
        rt = _extra[name]()
    elif name in BUILTIN:
        mod_name, cls_name = BUILTIN[name].split(":")
        rt = getattr(importlib.import_module(mod_name), cls_name)()
    else:
        raise errors.usage(f"unknown runtime: {name!r}", "invalid_value",
                           hint="runtimes: " + ", ".join(names()))
    _instances[name] = rt
    return rt


def detect(args: str) -> str | None:
    """The runtime whose CLI a process command line belongs to, or None."""
    for name in names(include_stub=stub_enabled()):
        if get(name).detect(args):
            return name
    return None


def cmd_runtimes_ls(ctx, a) -> dict:
    """`runtimes ls`: installed runtimes, versions, logins, caps, permission modes."""
    rows = []
    for name in names(include_stub=stub_enabled()):
        rt = get(name)
        check = rt.check()
        modes = []
        for mode in ("ask", "auto", "unattended"):
            try:
                rt.permission_argv(mode, "tui")
                modes.append(mode)
            except _Unsupported:
                pass
        rows.append({"name": name, **check.to_json(), "caps": rt.caps.to_json(), "permission_modes": modes})
    return {"runtimes": rows}
