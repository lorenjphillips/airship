"""Model, effort and context resolution without provider policy."""
from __future__ import annotations


import argparse
from typing import TYPE_CHECKING

from .. import config, errors, paths, runtimes, store, util
from ..model import ROLES
from ..runtimes.base import ModelInfo
from .notify import _conf, _dig, _raw
from .policy import _environment

if TYPE_CHECKING:
    from ..context import Ctx


def roster(ctx, runtime: str, refresh: bool = False) -> list:
    rt = runtimes.get(runtime)
    result = [ModelInfo.from_json(m.to_json()) for m in rt.roster(refresh=refresh)]
    configured = _conf(ctx.cfg, f"models.{runtime}", {}, host=ctx.host_id)
    ids = list(configured.get("extra") or [])
    for role in (*ROLES, "default"):
        for location in (f"models.{runtime}.{role}.model", f"hosts.{ctx.host_id}.models.{runtime}.{role}.model"):
            value = _dig(_raw(ctx.cfg), location)
            if value:
                ids.append(value)
    tiers = {**(_raw(ctx.cfg).get("tiers") or {}),
             **(_dig(_raw(ctx.cfg), f"hosts.{ctx.host_id}.tiers") or {})}
    for tier in tiers.values():
        value = (tier.get(runtime) or {}).get("model")
        if value:
            ids.append(value)
    windows = {**(_dig(_raw(ctx.cfg), f"models.{runtime}.windows") or {}),
               **(_dig(_raw(ctx.cfg), f"hosts.{ctx.host_id}.models.{runtime}.windows") or {})}
    existing = {m.id for m in result}
    for id in dict.fromkeys(ids):
        if id not in existing:
            result.append(ModelInfo(id=id, label=id, window=windows.get(id) or rt.context_window(id), sources=["config"]))
    for m in result:
        if m.id in windows:
            m.window, m.window_source = windows[m.id], "config"
    if rt.caps.custom_providers:
        from . import providers
        for provider in providers.records(ctx):
            result += [ModelInfo.from_json(m) for m in providers.models(ctx, provider)]
    return result


def validate_effort(ctx, runtime: str, model: str | None, effort: str | None) -> str | None:
    if effort is None:
        return None
    rt = runtimes.get(runtime)
    entry = next((m for m in roster(ctx, runtime) if m.id == model and m.sources != ["config"]), None)
    valid = entry.efforts if entry else rt.efforts(model)
    if not valid:
        valid = rt.efforts(None)
    if valid and effort not in valid:
        raise errors.usage(f"invalid effort {effort!r}; valid values: {', '.join(valid)}", "invalid_effort", details={"valid": valid})
    return effort


def parse_ctx_limit(value, window: int | None = None) -> int:
    kind, number = util.parse_tokens(value)
    if kind == "pct" and window is None:
        raise errors.usage("a percentage requires a known context window", "invalid_ctx_limit",
                           hint="wait for a session window observation or configure models.<runtime>.windows.<model>; then retry")
    tokens = int(window * number / 100) if kind == "pct" else int(number)
    if tokens < 50000 or window is not None and tokens > window:
        raise errors.usage(f"context limit must be between 50000 and {window or 'the model window'}", "invalid_ctx_limit",
                           hint=f"valid range 50000..{window or '<window>'} tokens; or pass a share (70%, 0.7) or auto")
    return tokens


def _context(ctx, runtime, model, provider, recorded):
    rt = runtimes.get(runtime)
    entry = next((m for m in roster(ctx, runtime) if m.id == model and m.provider == provider), None)
    observed = rt.observed_window(recorded) if recorded else None
    if observed:
        return observed, "observed", entry
    if entry and entry.window:
        return entry.window, entry.window_source, entry
    window = None if provider else rt.context_window(model)
    source = "roster" if window and rt.caps.roster_source == "native" else "assumed"
    return window, source if window else "unknown", entry


def _context_limit(runtime, window, entry):
    if runtimes.get(runtime).caps.refresh_mode == "compact":
        pct = (entry.compact_pct if entry else None) or 0.95
        top = max(window or 0, (entry.max_window if entry else None) or 0)
        return int(top * pct) - 30000 if top else None
    return window


def _default_limit(ctx, runtime):
    limit = _conf(ctx.cfg, f"context.{runtime}.limit", None, host=ctx.host_id)
    if limit is not None:
        return limit, f"config:context.{runtime}.limit"
    rt = runtimes.get(runtime)
    pct = _conf(ctx.cfg, f"context.{runtime}.limit_pct", 70 if rt.caps.refresh_mode == "handoff" else None, host=ctx.host_id)
    return (f"{pct}%", f"derived:{pct}%") if pct is not None else (None, "runtime native")


def _refresh_context(ctx, name):
    """Reconcile stored thresholds without initiating a refresh or restarting a runtime."""
    from . import state
    if ctx is None:
        from ..context import Ctx
        from . import notify
        ctx = Ctx(cfg=notify._load_cfg(), host_id=notify._self_id())
    with store.locked(store.lock_path(paths.unit_state(name))):
        recorded = state.get(name) or {}
        if not recorded.get("runtime") or recorded.get("move"):
            return recorded
        window, source, entry = _context(ctx, recorded["runtime"], recorded.get("model"), recorded.get("provider"), recorded)
        fields = {"ctx_window": window, "window_source": source}
        limit, limit_source = recorded.get("ctx_limit"), recorded.get("ctx_limit_source")
        # Old in-place adoptions never initialized a policy. An existing numeric
        # limit is ambiguous: even an assumed-window-sized value may be deliberate.
        if limit is None and not limit_source:
            limit, limit_source = _default_limit(ctx, recorded["runtime"])
            if limit is not None and util.parse_tokens(limit)[0] == "pct":
                limit_source = f"derived:{util.parse_tokens(limit)[1]:g}%"
        if limit_source and limit_source.startswith("derived:"):
            limit = parse_ctx_limit(limit_source.removeprefix("derived:"), window) if window else None
        elif limit is not None and not isinstance(limit, int):
            limit = parse_ctx_limit(limit, None)
        maximum = _context_limit(recorded["runtime"], window, entry)
        # Observation clamps derived limits only; an explicit choice survives window changes.
        if limit is not None and maximum is not None and (limit_source or "").startswith("derived:"):
            limit = min(limit, maximum)
        fields.update(ctx_limit=limit, ctx_limit_source=limit_source)
        if any(recorded.get(k) != v for k, v in fields.items()):
            recorded = state.update(name, **fields)
            spec_path = paths.unit_dir(name) / "spec.json"
            if spec_path.exists():
                store.update_json(spec_path, lambda spec: {**spec, "ctx_limit": limit, "ctx_limit_source": limit_source})
        return recorded


def resolve(ctx, role: str, runtime: str, flags: dict) -> dict:
    rt = runtimes.get(runtime)
    cfg, host = ctx.cfg, ctx.host_id
    fw = ctx.fw
    tier = flags.get("tier")
    if not tier and flags.get("framework_role") in fw.roles:
        tier = fw.roles[flags["framework_role"]].tier
    if not tier:
        tier = fw.tiers.default
    level = fw.tiers.get(tier) if tier else None
    if tier and not level and not _conf(cfg, f"tiers.{tier}", None, host=host):
        raise errors.not_found(f"no tier {tier}", "tier_not_found")
    sources, values = {}, {}
    recorded = flags.get("state") or flags.get("unit_state") or {}
    for field in ("model", "effort", "provider"):
        candidates = [(flags.get(field), "explicit"), (recorded.get(field), "unit")]
        preserve_default = field in (flags.get("settings") or {}).get("preserve_runtime_defaults", [])
        if tier and not preserve_default:
            candidates.append((_conf(cfg, f"tiers.{tier}.{runtime}.{field}", None, host=host), f"tier:{tier}"))
            if level:
                table = getattr(level, field, {})
                candidates.append((table.get(runtime, table.get("*")), f"tier:{tier}"))
        for key in (() if preserve_default else (f"models.{runtime}.{role}.{field}", f"models.{runtime}.default.{field}")):
            candidates.extend([(_dig(_raw(cfg), f"hosts.{host}.{key}"), f"config:hosts.{host}.{key}"),
                               (_dig(_raw(cfg), key), f"config:{key}")])
        values[field], sources[field] = next(((v, src) for v, src in candidates if v is not None),
                                             (None, "runtime default" if field == "model" else "none"))
    values["provider"] = values.get("provider") or None
    provider = values["provider"]
    if provider:
        from . import providers
        if not rt.caps.custom_providers:
            raise errors.refused("runtime does not support custom providers", "provider_unsupported")
        record = providers.get(ctx, provider)
        if record["wire_api"] not in rt.caps.provider_wire_apis:
            raise errors.refused("runtime does not support this provider wire API", "provider_unsupported",
                                 hint="configure a gateway exposing the Responses API")
        if not values["model"]:
            raise errors.usage("select a model with the provider", "invalid_provider")
        if sources["effort"].startswith("tier:"):
            values["effort"] = None
            sources["effort"] = "none"
    observation = recorded if all(values[k] == recorded.get(k) for k in ("model", "provider")) else {}
    window, window_source, entry = _context(ctx, runtime, values["model"], provider, observation)
    warning = None
    if values["model"] and (not entry or entry.sources == ["config"]):
        warning = f"{values['model']} not in {runtime} roster"
        ctx.warn("model_unverified", warning)
    if not provider:
        values["effort"] = validate_effort(ctx, runtime, values["model"], values["effort"])
    saved = flags if flags.get("ctx_limit_source") else recorded
    recorded_limit = saved.get("ctx_limit")
    recorded_source = saved.get("ctx_limit_source") or "unit"
    if recorded_source.startswith("derived:"):
        recorded_limit = recorded_source.removeprefix("derived:") if window else None
    candidates = [(None if flags.get("ctx_limit_source") else flags.get("ctx_limit"), "explicit"),
                  (_environment("AIRSHIP_CTX_LIMIT"), "env:AIRSHIP_CTX_LIMIT"), (recorded_limit, recorded_source)]
    limit, source = next(((v, s) for v, s in candidates if v is not None), (None, "runtime native"))
    if limit is None:
        if recorded_source.startswith("derived:"):
            source = recorded_source
        else:
            limit, source = _default_limit(ctx, runtime)
        if source.startswith("derived:"):
            limit = source.removeprefix("derived:") if window else None
    if limit is not None:
        maximum = _context_limit(runtime, window, entry)
        # Stored limits can outlive a window change; new explicit values must still validate.
        if source == recorded_source and (flags.get("ctx_limit") is None or flags.get("ctx_limit_source")) and maximum and isinstance(limit, int):
            limit = min(limit, maximum)
        try:
            if util.parse_tokens(limit)[0] == "pct":
                source = f"derived:{util.parse_tokens(limit)[1]:g}%"
                limit = parse_ctx_limit(limit, window)
            limit = parse_ctx_limit(limit, maximum)
        except errors.AirshipError as exc:
            if exc.code == "invalid_ctx_limit" and window_source in ("assumed", "unknown"):
                exc.hint = (f"context window is {window_source}; wait for a session window observation or "
                            f"configure models.{runtime}.windows.<model>; then retry")
            raise
        if window_source == "unknown":
            ctx.warn("model_unverified", "context window is unknown; the token limit could not be checked against it",
                     "wait for a session window observation or configure models.<runtime>.windows.<model>")
    sources["ctx_limit"] = source
    return {**values, "ctx_window": window, "window_source": window_source, "ctx_limit": limit, "sources": sources,
            "model_source": sources["model"], "model_warning": warning, "ctx_limit_source": source}


def cmd_models_ls(ctx: Ctx, a: argparse.Namespace) -> dict:
    result = {}
    for name in [a.runtime] if a.runtime else runtimes.names():
        rt = runtimes.get(name)
        check = rt.check()
        result[name] = {**check.to_json(), "roster_at": util.now(), "roster_source": rt.caps.roster_source,
                        "default_model": None, "default_source": "runtime default",
                        "models": [m.to_json() for m in roster(ctx, name, a.refresh) if a.all or not m.hidden]}
    return {"hosts": [{"id": ctx.host_id, "runtimes": result}]}


def cmd_models_defaults(ctx: Ctx, a: argparse.Namespace) -> dict:
    result = {"host": ctx.host_id, "role_runtimes": {role: config.resolved(ctx.cfg, ctx.host_id)["defaults"].get(f"{role}_runtime") for role in ROLES},
              "runtimes": {}, "problems": {}}
    for rt in runtimes.names():
        try:
            result["runtimes"][rt] = {role: resolve(ctx, role, rt, {}) for role in (*ROLES, "default")}
        except errors.AirshipError as exc:
            if exc.code != "invalid_ctx_limit":
                raise
            # A stored limit the current window no longer admits must not hide the other runtimes.
            result["runtimes"][rt] = {}
            result["problems"][rt] = f"ctx_limit: invalid ({exc.message}); run airship models ctx {rt} auto"
            ctx.warn("config_stale", f"{rt}: {exc.message}", f"airship models ctx {rt} auto")
    if not result["problems"]:
        del result["problems"]
    return result


def _save_changes(ctx, changes, host):
    if paths.host_file().exists() and not paths.config_file().exists():
        raise errors.refused("configuration changes require the controller", "not_controller")
    if ctx.dry_run:
        return
    with store.locked(store.lock_path(paths.config_file())):
        fresh = config.Config(raw=store.read_json(paths.config_file(), ctx.cfg.raw), implicit=False)
        for key, value in changes.items():
            config.set_(fresh, f"hosts.{host}.{key}" if host else key, value)
        config.save(fresh)
        ctx.cfg.raw = fresh.raw
    config.cmd_config_push(ctx, argparse.Namespace(host=host or "all"))


def cmd_models_use(ctx: Ctx, a: argparse.Namespace) -> dict:
    model = None if a.model == "default" else a.model
    if not getattr(a, "provider", None):
        validate_effort(ctx, a.runtime, model, a.effort)
    prefix = f"tiers.{a.tier}.{a.runtime}" if a.tier else f"models.{a.runtime}.{a.role}"
    changes = {prefix + ".model": model}
    if (provider := getattr(a, "provider", None)) is not None:
        changes[prefix + ".provider"] = provider
    if a.effort is not None:
        changes[prefix + ".effort"] = a.effort
    _save_changes(ctx, changes, getattr(a, "host", None))
    return {"changed": changes, **cmd_models_defaults(ctx, a)}


def _window(ctx, runtime: str) -> int | None:
    """The context window of `runtime`'s configured default model (None when unknown)."""
    try:
        rt = runtimes.get(runtime)
        model = (_dig(_raw(ctx.cfg), f"hosts.{ctx.host_id}.models.{runtime}.default.model")
                 or _dig(_raw(ctx.cfg), f"models.{runtime}.default.model"))
        entry = next((m for m in roster(ctx, runtime) if m.id == model), None)
        return entry.window if entry and entry.window else rt.context_window(model)
    except errors.AirshipError:
        return None


def cmd_models_ctx(ctx: Ctx, a: argparse.Namespace) -> dict:
    limit = None
    pct = 70 if runtimes.get(a.runtime).caps.refresh_mode == "handoff" else None
    if a.limit != "auto":
        kind, value = util.parse_tokens(a.limit)
        if kind == "tokens" and value <= 100 and str(a.limit).strip().isdigit():
            kind = "pct"  # `70` means 70%: a limit of 70 tokens could never be meant
        if kind == "pct":
            if not 1 <= value <= 95:
                raise errors.usage("percentage must be between 1 and 95", "invalid_ctx_limit",
                                   hint="use a share between 1% and 95%, a token count, or auto")
            pct = int(round(value))
        else:
            # Validate against the model window before anything is written.
            limit, pct = parse_ctx_limit(a.limit, _window(ctx, a.runtime)), None
    changes = {f"context.{a.runtime}.limit": limit, f"context.{a.runtime}.limit_pct": pct}
    host = getattr(a, "host", None)
    previous = {key: _conf(ctx.cfg, key, None, host=host) for key in changes}
    _save_changes(ctx, changes, host)
    try:
        defaults = cmd_models_defaults(ctx, a)
    except errors.AirshipError:
        _save_changes(ctx, previous, host)
        raise
    if (defaults.get("problems") or {}).get(a.runtime):
        _save_changes(ctx, previous, host)
        raise errors.usage(defaults["problems"][a.runtime], "invalid_ctx_limit", hint=f"airship models ctx {a.runtime} auto")
    return {"changed": changes, **defaults}
