"""`Ctx`: the per-invocation context every handler receives.

`cfg`, `host_id`, `caller`, `fw` and `host` are resolved lazily, on first use, by loaders that
`cli/main.py` injects (this module is L0 and imports nothing above it). A command that never
touches config never loads it.
"""

from __future__ import annotations

from typing import Any, Callable

from . import errors

Loader = Callable[["Ctx"], Any]
Emit = Callable[[dict], None]

_LAZY = ("cfg", "host_id", "caller", "fw", "host")


def _no_emit(ev: dict) -> None:
    return None


class Ctx:
    """Context for one command run.

    - `cfg`: the loaded `config.Config` (L1).
    - `host_id`: the id of the host executing the command.
    - `json`, `dry_run`, `forwarded`, `quiet`, `verbose`: invocation flags.
    - `emit(event_dict)`: streams one event (JSONL line in JSON mode, stderr text otherwise).
    - `caller`: `model.Caller`, resolved once by `core.policy.caller`.
    - `fw`: the active `framework.model.Framework`.
    - `host`: this host's `model.HostConfig`.
    - `warnings`: appended to the envelope's `warnings[]`.
    """

    def __init__(self, cfg: Any = None, host_id: str | None = None, json: bool = False,
                 dry_run: bool = False, forwarded: bool = False, emit: Emit | None = None, *,
                 loaders: dict[str, Loader] | None = None, command: str = "",
                 client: str = "cli", quiet: bool = False, verbose: bool = False) -> None:
        self._values: dict[str, Any] = {}
        if cfg is not None:
            self._values["cfg"] = cfg
        if host_id is not None:
            self._values["host_id"] = host_id
        self._loaders: dict[str, Loader] = dict(loaders or {})
        self.json = json
        self.dry_run = dry_run
        self.forwarded = forwarded
        self.emit: Emit = emit or _no_emit
        self.command = command
        self.client = client
        self.quiet = quiet
        self.verbose = verbose
        self.warnings: list[dict[str, Any]] = []
        self.raw_output: Any = None   # set by handlers whose output bypasses the envelope (`schema --raw`)
        self.stdin: Any = None        # binary stdin, only for commands that read it (`--stdin`, hook, _move recv)
        self.stdout: Any = None       # binary stdout, only for commands outside the envelope

    # lazily resolved values -------------------------------------------------------------------

    def _get(self, key: str) -> Any:
        if key not in self._values:
            loader = self._loaders.get(key)
            if loader is None:
                raise errors.internal(f"context value {key!r} has no loader")
            self._values[key] = loader(self)
        return self._values[key]

    def set(self, key: str, value: Any) -> None:
        """Override a lazy value (tests, forwarded calls)."""
        if key not in _LAZY:
            raise KeyError(key)
        self._values[key] = value

    def has(self, key: str) -> bool:
        """True when `key` is already resolved (does not trigger a loader)."""
        return key in self._values

    @property
    def cfg(self) -> Any:
        return self._get("cfg")

    @property
    def host_id(self) -> str:
        return self._get("host_id")

    @property
    def caller(self) -> Any:
        return self._get("caller")

    @property
    def fw(self) -> Any:
        return self._get("fw")

    @property
    def host(self) -> Any:
        return self._get("host")

    # warnings ----------------------------------------------------------------------------------

    def warn(self, code: str, message: str, hint: str | None = None) -> None:
        """Add a warning once (deduplicated by code + message)."""
        if code not in errors.WARNING_CODES:
            raise ValueError(f"unregistered warning code: {code!r}")
        w = {"code": code, "message": message, "hint": hint}
        if w not in self.warnings:
            self.warnings.append(w)
