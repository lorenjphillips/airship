"""FakeClock: a manual clock for util.now/util.sleep (refresh cooldowns, tick graces, timeouts)."""

from __future__ import annotations

import contextlib
from typing import Iterator

from airship import util


class FakeClock:
    """`sleep` advances time instantly; `advance` moves it by hand."""

    def __init__(self, start: float = 1_792_000_000.0) -> None:
        self._t = float(start)
        self._mono = 1000.0
        self.sleeps: list[float] = []

    def time(self) -> float:
        return self._t

    def monotonic(self) -> float:
        return self._mono

    def sleep(self, seconds: float) -> None:
        self.sleeps.append(seconds)
        self.advance(seconds)

    def advance(self, seconds: float) -> None:
        if seconds > 0:
            self._t += seconds
            self._mono += seconds

    @contextlib.contextmanager
    def installed(self) -> Iterator["FakeClock"]:
        prev = util.set_clock(self)
        try:
            yield self
        finally:
            util.set_clock(prev)
