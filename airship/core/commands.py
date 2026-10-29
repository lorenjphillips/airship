"""Host-local unit command discovery; adapters own all runtime policy."""
from __future__ import annotations

import argparse

from .. import errors, runtimes
from ..context import Ctx
from . import state, units


def cmd_commands(ctx: Ctx, a: argparse.Namespace) -> dict:
    st = state.get(a.target)
    unit = units._from_state(st) if st else units.find(a.target)
    cwd = unit.dir
    data = {"unit": unit.name, "host": ctx.host_id, "runtime": unit.runtime,
            "cwd": cwd, "commands": [], "mid_message": False}
    if not unit.runtime:
        return data
    if not cwd:
        raise errors.not_ready("The unit has no working directory", "starting",
                               hint="Wait for the unit to start, then retry.")
    data.update(runtimes.get(unit.runtime).commands(cwd, refresh=bool(a.refresh)))
    return data
