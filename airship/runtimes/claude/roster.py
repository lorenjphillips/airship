"""Merged Claude roster; model identifiers are always discovered or configured."""
from __future__ import annotations


import os
import re

from ... import paths
from ..base import ModelInfo
from ..base import _help, _json, _roster_cached, _tail
from . import session


def _model(name, source):
    return ModelInfo(name, name, 1_000_000 if name.endswith("[1m]") else 200_000,
                     sources=[source], window_source="id" if name.endswith("[1m]") else "assumed")


def roster(cfg=None, *, refresh: bool = False) -> list[ModelInfo]:
    cfg = cfg if cfg is not None else _json(paths.config_file(), {})
    def load():
        merged = {}
        for m in [*alias_models(), *settings_models(), *observed_models(), *config_models(cfg)]:
            if m.id in merged:
                old = merged[m.id]
                old.sources = list(dict.fromkeys(old.sources + m.sources))
                if m.window_source == "config":
                    old.window, old.max_window, old.window_source = m.window, m.max_window, m.window_source
            else:
                merged[m.id] = m
        levels = _efforts()
        for model in merged.values():
            model.efforts = list(levels)
        return list(merged.values())
    return _roster_cached("claude", refresh, load)


def alias_models() -> list[ModelInfo]:
    help_text = _help("claude")
    line = next((l for l in help_text.splitlines() if "--model " in l), "")
    aliases = re.findall(r"[\"']([A-Za-z][\w.\[\]-]*)[\"']", line)
    return [_model(name, "alias") for name in dict.fromkeys(aliases)]


def settings_models() -> list[ModelInfo]:
    settings = _json(session._root() / "settings.json", {}) or {}
    names = [settings.get("model"), os.getenv("ANTHROPIC_MODEL")]
    model_settings = settings.get("modelSettings")
    if isinstance(model_settings, dict):
        names.extend(model_settings)
    return [_model(name, "settings") for name in dict.fromkeys(n for n in names if isinstance(n, str) and n)]


def observed_models() -> list[ModelInfo]:
    try:
        files = sorted((session._root() / "projects").glob("*/*.jsonl"), key=lambda p: p.stat().st_mtime, reverse=True)[:20]
    except OSError:
        return []
    names = [(d.get("message") or {}).get("model") for f in files for d in _tail(f)]
    return [_model(n, "observed") for n in dict.fromkeys(n for n in names if isinstance(n, str) and n)]


def config_models(cfg) -> list[ModelInfo]:
    cfg = getattr(cfg, "raw", cfg)
    d = ((cfg or {}).get("models") or {}).get("claude") or {}
    names = d.get("extra") or []
    if isinstance(names, dict):
        names = list(names)
    windows = d.get("windows") or {}
    out = []
    for name in dict.fromkeys([*names, *windows]):
        if not isinstance(name, str):
            continue
        m = _model(name, "config")
        if isinstance(windows.get(name), int):
            m.window = windows[name]
            m.window_source = "config"
        out.append(m)
    return out


def _efforts():
    line = next((l for l in _help("claude").splitlines() if "--effort" in l), "")
    match = re.search(r"(?:choices:|\()\s*([^)]*)", line)
    return list(dict.fromkeys(re.findall(r"\b(?:none|minimal|low|medium|high|xhigh|max)\b", match[1] if match else line)))
