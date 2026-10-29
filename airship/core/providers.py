"""OpenAI-compatible provider metadata, explicit discovery and host-local credentials."""
from __future__ import annotations

import argparse
import json
import os
from urllib import error, request

from .. import config, errors, inventory, paths, secrets, store, transport


class _NoRedirect(request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def records(ctx):
    return config.resolved(ctx.cfg, ctx.host_id).get("providers", {})


def get(ctx, provider):
    secrets.validate_id(provider)
    record = records(ctx).get(provider)
    if record is None:
        raise errors.not_found("provider is not configured on this host", "provider_not_found",
                               hint=f"airship providers add {provider} --name NAME --base-url URL --stdin")
    config.validate_provider(provider, record)
    return {"id": provider, "wire_api": "responses", "headers": {}, "models": [], **record}


def require(ctx, runtime, provider, model):
    from .. import runtimes
    if not runtimes.get(runtime).caps.custom_providers:
        raise errors.refused("runtime does not support custom OpenAI-compatible providers", "provider_unsupported",
                             hint="airship runtimes ls")
    record = get(ctx, provider)
    if record["wire_api"] not in runtimes.get(runtime).caps.provider_wire_apis:
        raise errors.refused("runtime does not support this provider wire API", "provider_unsupported",
                             hint="configure a gateway exposing the Responses API, then select --wire-api responses")
    if not model:
        raise errors.usage("select a model with the provider", "invalid_provider", hint="pass --provider ID --model MODEL")
    if not secrets.available(provider):
        raise errors.refused("provider key is missing on this host", "provider_key_missing",
                             hint=f"airship providers key {provider} --stdin --host {ctx.host_id}")
    return record


def models(ctx, provider):
    record = get(ctx, provider)
    cached = store.read_json(paths.provider_models(), {}).get(provider, {})
    fetched = cached.get("models", []) if cached.get("base_url") == record["base_url"] else []
    return [{"id": name, "label": name, "provider": provider, "provider_name": record["name"],
             "sources": ["provider", "manual" if name in record["models"] else "fetched"]}
            for name in dict.fromkeys([*record["models"], *fetched])]


def _fetch(ctx, provider):
    record = get(ctx, provider)
    key = secrets.get(provider)
    req = request.Request(record["base_url"].rstrip("/") + "/models",
                          headers={**record["headers"], "Authorization": "Bearer " + key, "Accept": "application/json"})
    try:
        with request.build_opener(_NoRedirect()).open(req, timeout=10) as response:
            raw = response.read(2 * 1024 * 1024 + 1)
        if len(raw) > 2 * 1024 * 1024:
            raise ValueError()
        document = json.loads(raw)
        rows = document["data"]
        if not isinstance(rows, list) or any(not isinstance(row, dict) or not isinstance(row.get("id"), str) for row in rows):
            raise ValueError()
        names = list(dict.fromkeys(row["id"] for row in rows))
        config.validate_provider(provider, {**record, "models": names})
        if secrets.redact(names) != names:
            raise ValueError()
        return names
    except (OSError, ValueError, KeyError, TypeError, errors.AirshipError, error.URLError):
        raise errors.refused("provider model request failed; check the URL, key and models endpoint", "provider_request_failed",
                             hint=f"airship providers test {provider} --host {ctx.host_id}") from None


def _stdin(ctx):
    value = ctx.stdin.read(16386)
    if isinstance(value, bytes):
        try:
            value = value.decode("utf-8")
        except UnicodeError:
            raise errors.usage("API key must be UTF-8", "invalid_provider") from None
    return value.rstrip("\r\n")


def _key(ctx, provider, host, value=None, remove=False):
    host = host or ctx.host_id
    if inventory.is_local(ctx.cfg, host):
        if remove:
            secrets.remove(provider)
        else:
            secrets.set_(provider, value)
    else:
        argv = ["providers", "key", provider, "--remove" if remove else "--stdin"]
        result = transport.call(ctx.cfg, host, argv, input=None if remove else value)
        if not result.ok:
            raise errors.AirshipError.from_json(result.error)


def _save(ctx, host, provider, record):
    config._controller(ctx.cfg)
    if ctx.dry_run:
        return
    with store.locked(store.lock_path(paths.config_file())):
        fresh = config.Config(raw=store.read_json(paths.config_file(), ctx.cfg.raw), implicit=False)
        target = fresh.raw.setdefault("hosts", {}).setdefault(host, {}) if host else fresh.raw
        if record is None:
            target.setdefault("providers", {}).pop(provider, None)
        else:
            target.setdefault("providers", {})[provider] = record
        config.save(fresh)
        ctx.cfg.raw = fresh.raw
    config.cmd_config_push(ctx, argparse.Namespace(host=host or "all"))


def cmd_providers_add(ctx, a):
    config._controller(ctx.cfg)
    headers = {}
    for header in a.header or []:
        name, sep, value = header.partition("=")
        if not sep:
            raise errors.usage("header needs NAME=VALUE", "invalid_provider")
        headers[name] = value
    record = {"id": a.id, "name": a.name, "base_url": a.base_url.rstrip("/"),
              "wire_api": a.wire_api, "headers": headers, "models": list(dict.fromkeys(a.model or []))}
    config.validate_provider(a.id, record)
    host = getattr(a, "host", None)
    if host:
        inventory.get(ctx.cfg, host)
    if not ctx.dry_run:
        if a.stdin:
            value = _stdin(ctx)
            secrets.remember(value)
            if secrets.redact(record) != record:
                raise errors.usage("provider metadata must not contain its API key", "invalid_provider")
        _save(ctx, host, a.id, record)
        if a.stdin:
            _key(ctx, a.id, host, value)
    return {"provider": record, "host": host or ctx.host_id}


def cmd_providers_ls(ctx, a):
    return {"providers": [{**get(ctx, provider), "key_present": secrets.available(provider),
                           "models": models(ctx, provider)} for provider in records(ctx)]}


def cmd_providers_key(ctx, a):
    secrets.validate_id(a.id)
    if not ctx.dry_run:
        if a.remove:
            secrets.remove(a.id)
        else:
            secrets.set_(a.id, _stdin(ctx))
    return {"id": a.id, "key_present": not a.remove}


def cmd_providers_rm(ctx, a):
    config._controller(ctx.cfg)
    target = getattr(a, "host", None) or ctx.host_id
    secrets.validate_id(a.id)
    from .units import list_units
    used = False
    targets = [target] if getattr(a, "host", None) else [host.id for host in inventory.hosts(ctx.cfg)]
    for host in targets:
        if host == ctx.host_id:
            used = used or any(unit.provider == a.id for unit in list_units())
        else:
            result = transport.call(ctx.cfg, host, ["ls"])
            if not result.ok:
                raise errors.AirshipError.from_json(result.error)
            used = used or any(unit.get("provider") == a.id for unit in (result.data or {}).get("units", []))
    if used:
        raise errors.refused("provider is used by a managed unit", "provider_in_use", hint="close its units before removing the provider")
    if not ctx.dry_run:
        _key(ctx, a.id, target, remove=True)
        _save(ctx, getattr(a, "host", None), a.id, None)
    return {"removed": a.id}


def cmd_providers_test(ctx, a):
    names = _fetch(ctx, a.id)
    return {"id": a.id, "connected": True, "model_count": len(names)}


def cmd_providers_models(ctx, a):
    record = get(ctx, a.id)
    if a.refresh and not ctx.dry_run:
        names = _fetch(ctx, a.id)
        store.update_json(paths.provider_models(), lambda rows: {**rows, a.id: {"base_url": record["base_url"], "models": names}})
    return {"id": a.id, "models": models(ctx, a.id)}


def cmd__provider_exec(ctx, a):
    from . import policy, state
    secrets.validate_id(a.id)
    name = policy._environment("AIRSHIP_UNIT")
    launch_id = policy._environment("AIRSHIP_LAUNCH_ID")
    def refuse():
        raise errors.refused("provider execution does not match this unit's saved runtime launch", "provider_unavailable",
                             hint="restart the unit through airship to regenerate its launch plan")
    if not name or not launch_id or ctx.forwarded or ctx.caller.managed and ctx.caller.unit != name:
        refuse()
    with store.locked(store.lock_path(paths.unit_state(name))):
        unit = state.get(name) or {}
        if unit.get("provider") != a.id or unit.get("launch_id") != launch_id or unit.get("state") in ("stopped", "frozen", "done", "failed"):
            refuse()
        if getattr(a, "key", None):
            step = store.read_json(paths.unit_dir(name) / "exec.json", {}).get(a.key, {})
            if step.get("finished") is not None or unit.get("kind") != "runner":
                refuse()
            plan = step.get("provider_launch") or {}
            runtime = step.get("runtime")
        else:
            plan = unit.get("provider_launch") or {}
            runtime = unit.get("runtime")
        if not (a.argv and runtime and plan.get("runtime") == runtime and plan.get("provider") == a.id
                and plan.get("launch_id") == launch_id and plan.get("argv") == a.argv):
            refuse()
        env = dict(os.environ)
        env["AIRSHIP_PROVIDER_KEY"] = secrets.get(a.id)
    try:
        os.execvpe(plan["argv"][0], plan["argv"], env)
    except OSError:
        raise errors.refused("could not execute provider runtime", "provider_unavailable") from None
