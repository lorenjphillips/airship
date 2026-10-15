"""FakeTransport: scripted remote hosts with the `airship.transport` API."""

from __future__ import annotations

import contextlib
from typing import Any, Callable, Iterator
from unittest import mock

from airship import SCHEMA
from airship.model import Envelope

Responder = Callable[[str, list[str]], Envelope]


def _unreachable(command: str, host: str) -> Envelope:
    return Envelope(command=command, host=host, ok=False,
                    error={"kind": "unreachable", "code": "unreachable",
                           "message": f"{host} is unreachable", "hint": None, "details": {}})


class FakeTransport:
    """`responses[host]` is a callable (host, argv) -> Envelope or a fixed Envelope; hosts in
    `down` are unreachable; `flaky[host] = n` fails the next n calls with `unknown`.
    Every call is logged in `calls` as (verb, host, argv)."""

    def __init__(self, responses: dict[str, Responder | Envelope] | None = None) -> None:
        self.responses: dict[str, Responder | Envelope] = dict(responses or {})
        self.down: set[str] = set()
        self.flaky: dict[str, int] = {}
        self.calls: list[tuple[str, str, list[str]]] = []
        self.streams: dict[str, list[dict]] = {}
        self.piped: list[tuple[str, str, bytes]] = []
        self.pipe_bytes: bytes = b""

    def _respond(self, host: str, argv: list[str]) -> Envelope:
        command = " ".join(a for a in argv[:2] if not a.startswith("-"))
        if host in self.down:
            return _unreachable(command, host)
        if self.flaky.get(host, 0) > 0:
            self.flaky[host] -= 1
            return _unreachable(command, host)
        r = self.responses.get(host)
        if r is None:
            return Envelope(command=command, host=host, ok=True, data={})
        return r(host, argv) if callable(r) else r

    # --- the airship.transport API ----------------------------------------------------------

    def call(self, cfg, host: str, argv: list[str], *, timeout: float | None = 60,
             input: str | bytes | None = None) -> Envelope:
        self.calls.append(("call", host, list(argv)))
        payload_argv = [*argv[:-1], input.decode() if isinstance(input, bytes) else input] if argv[:1] == ["_move"] and argv[-1:] == ["-"] else argv
        return self._respond(host, payload_argv)

    def stream(self, cfg, host: str, argv: list[str], *, on_event: Callable[[dict], None],
               timeout: float | None = None, input: str | bytes | None = None, cancel=None) -> Envelope:
        self.calls.append(("stream", host, list(argv)))
        for ev in self.streams.get(host, []):
            on_event(ev)
        return self._respond(host, argv)

    def fanout(self, cfg, hosts: list[str], argv: list[str], *,
               timeout: float | None = 60) -> dict[str, Envelope]:
        return {h: self.call(cfg, h, argv, timeout=timeout) for h in hosts}

    def pipe(self, cfg, src: str, src_argv: list[str], dst: str, dst_argv: list[str], *,
             timeout: float | None = None) -> tuple[Envelope, Envelope]:
        self.calls.append(("pipe", f"{src}->{dst}", list(src_argv) + ["|"] + list(dst_argv)))
        self.piped.append((src, dst, self.pipe_bytes))
        return self._respond(src, src_argv), self._respond(dst, dst_argv)

    def ssh_argv(self, cfg, host: str, argv: list[str], *, tty: bool = False) -> list[str]:
        return ["ssh", *(["-t"] if tty else ["-T"]), host, ".airship/bin/airship", *argv]

    def ping(self, cfg, host: str, *, timeout: float = 10) -> bool:
        self.calls.append(("ping", host, []))
        return host not in self.down

    def classify(self, result: Any) -> str:
        if isinstance(result, Envelope):
            if result.ok:
                return "ok"
            kind = (result.error or {}).get("kind")
            if kind == "unreachable":
                return "unknown"
            if kind in ("refused", "usage", "not_found", "no_capacity"):
                return "refused"
            return "failed"
        return "unknown"

    @contextlib.contextmanager
    def installed(self) -> Iterator["FakeTransport"]:
        """Patch `airship.transport` functions to this fake."""
        from airship import transport as real
        names = ("call", "stream", "fanout", "pipe", "ssh_argv", "ping", "classify")
        with contextlib.ExitStack() as st:
            for n in names:
                st.enter_context(mock.patch.object(real, n, getattr(self, n)))
            yield self


def ok_envelope(command: str, host: str, data: Any = None) -> Envelope:
    return Envelope(command=command, host=host, ok=True, data=data if data is not None else {},
                    schema=SCHEMA)
