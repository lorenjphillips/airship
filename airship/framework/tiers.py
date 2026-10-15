"""Framework tier lookup; models are selected by host configuration."""
from __future__ import annotations
from typing import TYPE_CHECKING
from .. import errors
from .model import Framework
if TYPE_CHECKING:
    import argparse
    from ..context import Ctx


def effort_for(fw: Framework, tier: str, runtime: str) -> str | None:
    if fw.broken:
        raise errors.AirshipError("framework", f"configured framework is broken: {fw.broken}", code=fw.broken)
    level = fw.tiers.get(tier)
    if level is None:
        raise errors.not_found(f"unknown tier: {tier}", "tier_not_found",
                               hint="use --effort or airship framework use default")
    return level.effort.get(runtime, level.effort.get("*"))


def cmd_tiers_ls(ctx: Ctx, a: argparse.Namespace) -> dict:
    from . import loader
    return {"default": ctx.fw.tiers.default, "order": ctx.fw.tiers.order,
            "tiers": loader._tier_rows(ctx.fw, ctx.cfg)}
