"""Fakes for the unit layer (docs/spec/testing.md §1): every one satisfies the real interface,
which tests/test_contract.py checks."""

from .clock import FakeClock
from .procs import FakeProcs
from .runtime import FakeRuntime
from .tmux import FakeServer
from .transport import FakeTransport

__all__ = ["FakeClock", "FakeProcs", "FakeRuntime", "FakeServer", "FakeTransport"]
