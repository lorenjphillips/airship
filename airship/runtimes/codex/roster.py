"""Native Codex model roster with bounded command and cache fallback."""
from __future__ import annotations


import json

from ... import util
from ..base import ModelInfo
from ..base import _json, _roster_cached
from . import session


def roster(cfg=None, *, refresh: bool = False) -> list[ModelInfo]:
    def load():
        out = []
        for m in debug_models() or models_cache():
            if not isinstance(m, dict) or not isinstance(m.get("slug"), str) or not m["slug"]:
                continue
            pct = m.get("effective_context_window_percent")
            levels = m.get("supported_reasoning_levels")
            levels = levels if isinstance(levels, list) else []
            window, maximum = m.get("context_window"), m.get("max_context_window")
            priority = m.get("priority")
            out.append(ModelInfo(m["slug"], m.get("display_name") or m["slug"], window if type(window) is int and window > 0 else None,
                                 maximum if type(maximum) is int and maximum > 0 else None,
                                 pct / 100 if type(pct) in (int, float) and 0 < pct <= 100 else None,
                                 [l["effort"] for l in levels if isinstance(l, dict) and isinstance(l.get("effort"), str)],
                                 m.get("default_reasoning_level"), m.get("visibility", "list") != "list",
                                 priority if type(priority) is int else None, sources=["roster"], window_source="roster"))
        return sorted(out, key=lambda m: (m.hidden, m.priority if m.priority is not None else 10**9, m.id))
    return _roster_cached("codex", refresh, load)


def debug_models() -> list[dict]:
    p = util.run(["codex", "debug", "models"], timeout=5)
    if not p.ok:
        return []
    try:
        d = json.loads(p.out)
        return _models(d)
    except (ValueError, AttributeError):
        return []


def models_cache() -> list[dict]:
    return _models(_json(session._root() / "models_cache.json"))


def _models(value):
    value = value.get("models") if isinstance(value, dict) else value
    return value if isinstance(value, list) else []
