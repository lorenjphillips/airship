"""argv → Ctx → handler → envelope + exit code (00-architecture.md §3.1, cli.md §1–§3).

The only module that prints envelopes and returns exit codes. Input is read only when requested;
commands never prompt. Service failures retain their registered exit kind.
"""

from __future__ import annotations

import argparse
import importlib
import io
import json
import os
import platform as _platform
import sys
from typing import Any, Callable
from pathlib import Path

from .. import FRAMEWORK_API, MOVE_API, SCHEMA, VERSION, config, errors, paths, transport, util
from ..context import Ctx
from ..errors import AirshipError
from ..host import platform
from ..model import HOST_ID_RE, IMPLICIT_HOST, Envelope
from . import catalog, envelope, text

# Commands that must run even when config.json is broken (cli.md §6.1).
_CONFIG_TOLERANT = {("config", "validate"), ("doctor",), ("hook",), ("host", "setup-prompt")}

_GLOBAL_BOOL = {"--json": "json", "--dry-run": "dry_run", "-q": "quiet", "--quiet": "quiet",
                "-v": "verbose", "--verbose": "verbose", "-h": "help_", "--help": "help_",
                "-V": "version", "--version": "version"}


# ---------------------------------------------------------------------------------------------
# Parsing


def _json_requested(argv: list[str]) -> bool:
    head = argv[:argv.index("--")] if "--" in argv else argv
    return "--json" in head or os.environ.get("AIRSHIP_JSON") == "1"


def _leading_globals(argv: list[str]) -> tuple[dict[str, Any], list[str]]:
    """Global flags given before the command path (`airship --json status`)."""
    g: dict[str, Any] = {}
    i = 0
    while i < len(argv) and argv[i].startswith("-"):
        tok = argv[i]
        if tok in _GLOBAL_BOOL:
            g[_GLOBAL_BOOL[tok]] = True
            i += 1
        elif tok == "--host":
            if i + 1 >= len(argv):
                raise errors.usage("--host needs a value", "bad_args")
            g["host"] = argv[i + 1]
            i += 2
        elif tok.startswith("--host="):
            g["host"] = tok.split("=", 1)[1]
            i += 1
        else:
            raise errors.usage(f"unknown option before the command: {tok}", "bad_args",
                               hint="airship commands")
    return g, argv[i:]


def _split_passthrough(parser: argparse.ArgumentParser, spec: catalog.CommandSpec,
                       argv: list[str], role_flags=None) -> tuple[list[str], list[str]]:
    """Separate flags the parser doesn't know (framework role flags). An unknown flag takes the
    next token as its value only with `=` or once every positional slot is filled."""
    known_opts = set(parser._option_string_actions)  # noqa: SLF001 (stdlib, stable)
    takes_value = {o for o, act in parser._option_string_actions.items()  # noqa: SLF001
                   if act.nargs != 0}
    slots = sum(1 for a in spec.args if a.positional and a.type != "argv")
    known: list[str] = []
    extra: list[str] = []
    filled = 0
    i = 0
    while i < len(argv):
        tok = argv[i]
        if tok.startswith("-") and tok != "-":
            name = tok.split("=", 1)[0]
            if name in known_opts:
                known.append(tok)
                if name in takes_value and "=" not in tok and i + 1 < len(argv):
                    known.append(argv[i + 1])
                    i += 1
            else:
                extra.append(tok)
                takes_role_value = role_flags is not None and role_flags.get(name) not in (None, "bool")
                if ("=" not in tok and (takes_role_value or filled >= slots and (role_flags or {}).get(name) != "bool") and i + 1 < len(argv)
                        and not argv[i + 1].startswith("-")):
                    extra.append(argv[i + 1])
                    i += 1
        else:
            if filled < slots:
                known.append(tok)
                filled += 1
            else:
                extra.append(tok)
        i += 1
    return known, extra


def parse(argv: list[str]) -> tuple[catalog.CommandSpec, argparse.Namespace]:
    """argv → (command spec, namespace). Raises usage errors; never prints or exits."""
    leading, rest = _leading_globals(list(argv))
    if leading.pop("version", False):
        # `airship --version` and `-V` are aliases of `airship version`.
        if rest:
            raise errors.usage("--version takes no command", "bad_args", hint="airship version")
        spec = catalog.find("version")
        assert spec is not None
        ns = argparse.Namespace(json=False, host=None, dry_run=False, quiet=False, verbose=False,
                                help_=False, extra=[], argv=[], provided=set(), original_tail=[])
        for k, v in leading.items():
            setattr(ns, k, v)
        return spec, ns
    if not rest:
        spec = catalog.find("help")
        assert spec is not None
        ns = argparse.Namespace(command=[], json=False, host=None, dry_run=False, quiet=False,
                                verbose=False, help_=False, extra=[], argv=[])
        for k, v in leading.items():
            setattr(ns, k, v)
        return spec, ns
    spec, tail = catalog.match(rest)
    if spec is None:
        raise errors.usage(f"unknown command: {rest[0]}", "bad_args", hint="airship commands")
    head = tail[:tail.index("--")] if "--" in tail else tail
    if leading.get("help_") or "-h" in head or "--help" in head:
        help_spec = catalog.find("help")
        assert help_spec is not None
        return help_spec, argparse.Namespace(
            command=list(spec.path), json=bool(leading.get("json") or "--json" in head),
            host=None, dry_run=False, quiet=False, verbose=False, help_=False, extra=[], argv=[])
    after: list[str] = []
    if any(a.type == "argv" for a in spec.args) and "--" in tail:
        cut = tail.index("--")
        tail, after = tail[:cut], tail[cut + 1:]
    parser = catalog.build_parser(spec)
    original_tail = list(tail)
    extra: list[str] = []
    if spec.passthrough:
        tail, extra = _split_passthrough(parser, spec, tail)
    ns = parser.parse_args(tail)
    ns.provided = {tok.split("=", 1)[0] for tok in tail if tok.startswith("--")}
    ns.extra = extra
    ns.argv = after
    ns.original_tail = original_tail
    for k, v in spec.defaults.items():
        setattr(ns, k, v)
    for k, v in leading.items():
        if k == "host" and getattr(ns, "host", None):
            raise errors.usage("--host given twice", "bad_args")
        if v is True or k == "host":
            setattr(ns, k, v)
    if getattr(ns, "help_", False):
        help_spec = catalog.find("help")
        assert help_spec is not None
        hns = argparse.Namespace(command=list(spec.path), json=ns.json, host=None, dry_run=False,
                                 quiet=ns.quiet, verbose=ns.verbose, help_=False, extra=[], argv=[])
        return help_spec, hns
    return spec, ns


# ---------------------------------------------------------------------------------------------
# Context


def _load_cfg(ctx: Ctx) -> Any:
    from .. import config
    return config.load()


def _load_host_id(ctx: Ctx) -> str:
    from .. import inventory
    return inventory.self_id(ctx.cfg)


def _load_caller(ctx: Ctx) -> Any:
    from ..core import policy
    return policy.caller(ctx.cfg)


def _load_fw(ctx: Ctx) -> Any:
    from ..framework import loader
    if ctx.command == "framework show":
        with loader._read_only_builtins():
            return loader.load(ctx.cfg, repo=getattr(ctx, "_repo", None))
    return loader.load(ctx.cfg, repo=getattr(ctx, "_repo", None))


def _load_host(ctx: Ctx) -> Any:
    from .. import inventory
    return inventory.get(ctx.cfg, ctx.host_id)


LOADERS: dict[str, Callable[[Ctx], Any]] = {
    "cfg": _load_cfg, "host_id": _load_host_id, "caller": _load_caller, "fw": _load_fw,
    "host": _load_host,
}


def make_ctx(spec: catalog.CommandSpec, ns: argparse.Namespace, *, json_mode: bool,
             emit: Callable[[dict], None] | None = None, overrides: dict | None = None) -> Ctx:
    ctx = Ctx(json=json_mode, dry_run=bool(getattr(ns, "dry_run", False)),
              forwarded=os.environ.get("AIRSHIP_FORWARDED") == "1", emit=emit,
              loaders=LOADERS, command=spec.name,
              client=os.environ.get("AIRSHIP_CLIENT", "cli") or "cli",
              quiet=bool(getattr(ns, "quiet", False)), verbose=bool(getattr(ns, "verbose", False)))
    cwd = Path(getattr(ns, "cwd", None) or Path.cwd())
    ctx._repo = str(cwd) if cwd.is_dir() else None
    for k, v in (overrides or {}).items():
        if k in ("emit", "stdin", "stdout"):
            setattr(ctx, k, v)
        else:
            ctx.set(k, v)
    def start_unit(unit_spec):
        from ..core import units, status
        from ..model import Activity, Observation, PERMISSION_LABELS
        unit = units.start(ctx, unit_spec)
        remote = getattr(ctx, "_airship_remote_start", None)
        if remote and remote.get("unit", {}).get("id") == unit.id:
            return remote
        result = {"unit": status.unit_json(unit, Activity("starting"), Observation(session_id=unit.session_id)),
                  "attach": f"airship attach {unit.id}",
                  "permissions": {"mode": unit.permission, "label": PERMISSION_LABELS[unit.permission],
                                  "explanation": "Host permission policy applies to this unit.",
                                  "undo": f"airship host set {unit.host} --permissions ask"},
                  "resolved": {"model": unit.model, "effort": unit.effort, "ctx_limit": unit.ctx_limit}}
        return units.dry_run_result(ctx, result, unit)
    def unit_targets():
        from ..core import units
        return [u.id for u in units.list_units()]
    ctx._unit_targets = unit_targets
    ctx._start_unit = start_unit
    return ctx


def _safe_host(ctx: Ctx | None) -> str:
    if ctx is None:
        return IMPLICIT_HOST
    try:
        return ctx.host_id
    except Exception:  # never fail while reporting
        return IMPLICIT_HOST


# ---------------------------------------------------------------------------------------------
# Running


def _not_implemented(spec: catalog.CommandSpec) -> AirshipError:
    """The catalog names a handler that does not resolve: a packaging bug, reported as internal."""
    err = errors.not_implemented(spec.name)
    err.details["handler"] = spec.handler
    return err


def resolve_handler(spec: catalog.CommandSpec) -> Callable[[Ctx, argparse.Namespace], Any] | None:
    mod_name, fn_name = spec.module_and_function()
    try:
        mod = importlib.import_module(mod_name)
    except ImportError:
        return None
    fn = getattr(mod, fn_name, None)
    return fn if callable(fn) else None


def _operator_needed(spec: catalog.CommandSpec, ns: argparse.Namespace) -> bool:
    if spec.operator_only:
        return True
    for a in spec.args:
        value = getattr(ns, a.name, None)
        if a.operator_only and value not in (None, False, [], ""):
            return True
        for v in a.operator_only_values:
            if value is None:
                continue
            if v.startswith("!") and value != v[1:]:
                return True
            if not v.startswith("!") and value == v:
                return True
    return False


def _check_globals(spec: catalog.CommandSpec, ns: argparse.Namespace) -> None:
    if getattr(ns, "dry_run", False) and not spec.accepts_dry_run:
        raise errors.usage(f"`{spec.name}` does not take --dry-run (it changes nothing)",
                           "bad_args")
    host = getattr(ns, "host", None)
    if host is None:
        return
    if spec.host_flag == "none":
        raise errors.usage(f"`{spec.name}` does not take --host", "bad_args",
                           hint=f"airship help {spec.name}")
    if host not in ("all", "auto") and not HOST_ID_RE.match(host):
        raise errors.usage(f"invalid host id: {host!r}", "invalid_value")
    if host == "all" and spec.scope != "fanout" and spec.path not in (("config", "push"), ("framework", "use")):
        raise errors.usage(f"`{spec.name}` does not fan out; pass one host", "bad_args")
    if host == "auto" and spec.scope != "auto":
        raise errors.usage(f"--host auto only applies to commands that start units", "bad_args")


def _strip_host(argv: list[str]) -> list[str]:
    out, skip = [], False
    for i, tok in enumerate(argv):
        if tok == "--" and not skip:
            return out + argv[i:]
        if skip:
            skip = False
            continue
        if tok == "--host":
            skip = True
            continue
        if tok.startswith("--host="):
            continue
        out.append(tok)
    return out


def _forward_argv(spec, ns):
    argv = list(spec.path)
    for arg in spec.args:
        value = getattr(ns, arg.name, None)
        if arg.type == "argv" or value is None:
            continue
        if arg.flags and value == arg.default and not set(arg.flags).intersection(getattr(ns, "provided", ())):
            continue
        if arg.positional:
            argv.extend(value if isinstance(value, list) else [str(value)])
        elif arg.type == "bool":
            if value:
                argv.append(arg.flags[-1])
        else:
            for item in value if arg.repeatable else [value]:
                text = str(item)
                if text.startswith("-"):
                    argv.append(f"{arg.flags[-1]}={text}")
                else:
                    argv.extend([arg.flags[-1], text])
    for key, flag in (("dry_run", "--dry-run"), ("quiet", "--quiet"), ("verbose", "--verbose")):
        if getattr(ns, key, False):
            argv.append(flag)
    argv.extend(getattr(ns, "extra", []))
    if getattr(ns, "argv", []):
        argv.extend(["--", *ns.argv])
    return argv


def _target_host(ctx, spec, ns):
    """Resolve unit/pane targets before handing a host-local name to a service."""
    from .. import inventory
    arg = next((a for a in spec.args if a.type == "target"), None)
    if arg is None or spec.scope != "remote":
        return
    target = getattr(ns, arg.name)
    explicit, name = inventory.parse_target(target, ctx.cfg)
    host = getattr(ns, "host", None)
    if explicit:
        if host and inventory.get(ctx.cfg, host).id != explicit:
            raise errors.usage("target host and --host disagree", "bad_args")
        ns.host = explicit
        setattr(ns, arg.name, name)
        return
    if host or ctx.forwarded or ":%" in name or name.startswith("%"):
        return
    from ..core import units
    if any(u.name == name for u in units.list_units()):
        return
    peers = [h.id for h in inventory.hosts(ctx.cfg) if h.id != ctx.host_id]
    matches = [hid for hid, env in transport.fanout(ctx.cfg, peers, ["ls"]).items()
               if env.ok and any(u.get("name") == name for u in (env.data or {}).get("units", []))]
    if len(matches) > 1:
        raise errors.ambiguous(f"unit {name} exists on several hosts", [f"{h}:{name}" for h in matches])
    if matches:
        ns.host = matches[0]


def _decision_host(ctx, spec, ns):
    if (spec.path not in (("answer",), ("decisions", "get"), ("decisions", "resolve")) or getattr(ns, "host", None)
            or ctx.forwarded or not ns.id or getattr(ns, "accept_all", False)):
        return
    from .. import inventory
    from ..core import decisions
    try:
        decisions.get(ns.id)
        return
    except AirshipError as exc:
        if exc.code != "decision_not_found":
            raise
    peers = [h.id for h in inventory.hosts(ctx.cfg) if h.id != ctx.host_id]
    matches = [hid for hid, env in transport.fanout(ctx.cfg, peers, ["decisions", "ls", "--status", "all"]).items()
               if env.ok and any(d.get("id") == ns.id for d in (env.data or {}).get("decisions", []))]
    if len(matches) > 1:
        raise errors.ambiguous(f"decision {ns.id} exists on several hosts", [f"{hid}:{ns.id}" for hid in matches])
    if matches:
        ns.host = matches[0]


def _aggregate(ctx, spec, ns):
    from .. import inventory
    targets = [h.id for h in inventory.hosts(ctx.cfg)]
    responses = transport.fanout(ctx.cfg, targets, _forward_argv(spec, ns))
    result = {field: [] for field in ns.aggregate_fields}
    failures = {}
    for host, env in responses.items():
        for field in ns.aggregate_fields:
            result[field].extend((env.data or {}).get(field, []))
        for warning in env.warnings:
            ctx.warn(warning["code"], warning["message"], warning.get("hint"))
        if not env.ok:
            failures[host] = env.error
    if failures:
        raise errors.AirshipError("partial", "some hosts failed", data=result, details={"hosts": failures})
    return envelope.ok(spec.name, ctx.host_id, result, ctx.warnings)


def _send_input(ctx, ns):
    if not ns.file and not ns.stdin:
        return
    try:
        value = ctx.stdin.read() if ns.stdin or ns.file == "-" else Path(ns.file).read_bytes()
        ns.text = value.decode("utf-8") if isinstance(value, bytes) else value
    except (OSError, UnicodeError) as exc:
        raise errors.usage(f"cannot read message: {exc}", "invalid_value") from exc
    ns.file, ns.stdin = None, False


def _launch_permissions(ctx, ns, result):
    from ..model import PERMISSION_LABELS
    unit = result.get("unit", {})
    current = result.get("permissions") or {}
    mode = current.get("mode", "ask")
    host = unit.get("host") or ctx.host_id
    name = unit.get("name", "unit")
    definition = ctx.fw.roles.get(getattr(ns, "role", ""))
    recommended = unit.get("role") == "orchestrator" or (definition and definition.requires_unattended == "recommended")
    explanation = {"ask": "Commands outside the role's allowlist stop for the operator and appear as needs_you.",
                   "auto": "The runtime reviewer approves routine commands and asks the operator about risky ones.",
                   "unattended": "Agents run every command without asking and without a sandbox."}[mode]
    if recommended and mode != "unattended":
        explanation += (f" Inspect a blocker with airship dialog {host}:{name}."
                        " Headless lanes remain restricted; denials appear in their results."
                        f' To use Full Access: airship host set {host} --permissions unattended --confirm "unattended {host}"')
    result["permissions"] = {**current, "mode": mode, "label": PERMISSION_LABELS[mode],
                             "explanation": explanation, "undo": f"airship host set {host} --permissions ask",
                             "recommended": bool(recommended)}


def _route(ctx: Ctx, spec: catalog.CommandSpec, ns: argparse.Namespace,
           raw_argv: list[str]) -> Envelope | None:
    """Forward a `--host <id>` call to a remote host; None when it runs here."""
    host = getattr(ns, "host", None)
    if (host is None or host in ("all", "auto") or spec.host_flag != "route" or ctx.forwarded
            or spec.scope == "controller"):
        return None
    from .. import inventory
    if inventory.is_local(ctx.cfg, host):
        return None
    if spec.path == ("attach",) and not ctx.dry_run:
        if not sys.stdin.isatty():
            raise errors.usage("attach needs a terminal", "no_tty")
        return envelope.ok(spec.name, ctx.host_id, {"exec": {"argv": transport.ssh_argv(
            ctx.cfg, host, _strip_host(raw_argv), tty=True)}})
    streaming = spec.streaming is True or (isinstance(spec.streaming, str)
                                           and bool(getattr(ns, spec.streaming[2:].replace("-", "_"), False)))
    if streaming:
        if spec.path == ("transcript",):
            # Keep remote stdin open for the subscription, then relay local EOF.
            import queue
            import threading
            from ..host.filewatch import FileWatch
            control = queue.Queue()
            stopped = threading.Event()
            def stdin_closed():
                with FileWatch(None, ctx.stdin) as watch:
                    while not stopped.is_set() and watch.wait():
                        pass
                control.put(None)
            monitor = threading.Thread(target=stdin_closed, daemon=True)
            monitor.start()
            try:
                env = transport.stream(ctx.cfg, host, _strip_host(raw_argv), input=control,
                                       on_event=lambda line: ctx.emit(line.get("event", line)))
            finally:
                stopped.set()
                control.put(None)
                monitor.join(timeout=1)
        else:
            env = transport.stream(ctx.cfg, host, _strip_host(raw_argv),
                                   on_event=lambda line: ctx.emit(line.get("event", line)))
    else:
        env = transport.call(ctx.cfg, host, _strip_host(raw_argv),
                             input=ctx.stdin.read(16386) if not ctx.dry_run and spec.path == ("providers", "key") and getattr(ns, "stdin", False) else None)
    if env.schema.split("/")[0:2] != SCHEMA.split("/")[0:2]:
        raise errors.refused(f"{host} speaks {env.schema}, this host {SCHEMA}", "version_skew",
                             hint=f"airship host deploy {host}")
    env.command = spec.name
    return env


def _run(spec: catalog.CommandSpec, ns: argparse.Namespace, ctx: Ctx,
         raw_argv: list[str] | None = None) -> tuple[Envelope, Any]:
    """Run one parsed command. Returns (envelope, raw handler result)."""
    result: Any = None
    caller_token = None
    try:
        _check_globals(spec, ns)
        if ctx.forwarded and getattr(ns, "host", None) in ("all", "auto"):
            raise errors.usage("a forwarded invocation cannot fan out or place on another host", "bad_args")
        if spec.path not in _CONFIG_TOLERANT and not (spec.path == ("config", "get")
                                                      and getattr(ns, "raw", False)):
            from .. import config
            config.resolved(ctx.cfg)
            for warning in ctx.fw.warnings:
                ctx.warn(warning["code"], warning["message"], warning.get("hint"))
            for key in config._unknown(ctx.cfg.raw):
                ctx.warn("unknown_config_key", f"unknown config key: {key}")
        if getattr(ns, "tier", None) and ctx.fw.broken:
            raise errors.AirshipError("framework", "configured framework is broken", code=ctx.fw.broken)
        if spec.path == ("lane",) and ns.role in ctx.fw.roles:
            definition = ctx.fw.roles[ns.role]
            known, extra = _split_passthrough(catalog.build_parser(spec), spec, ns.original_tail,
                                            {"--" + f.name: f.type for f in definition.flags})
            parsed = catalog.build_parser(spec).parse_args(known)
            ns.role, ns.ref, ns.extra = parsed.role, parsed.ref, extra
        try:
            caller = ctx.caller
        except AirshipError:
            if spec.path not in _CONFIG_TOLERANT and not (spec.path == ("config", "get") and ns.raw):
                raise
            from .. import config
            from ..core import policy
            caller = policy.caller(config.Config())
            ctx.set("caller", caller)
        caller_token = transport._caller.set(json.dumps(caller.to_json(), separators=(",", ":")))
        if _operator_needed(spec, ns):
            from ..core import policy
            flag = bool(getattr(ns, "operator", False)) if spec.operator_flag else True
            policy.require_operator(ctx, flag)
        if spec.reads_stdin and ctx.stdin is None:
            ctx.stdin = sys.stdin.buffer
        if spec.path == ("send",):
            _send_input(ctx, ns)
        elif spec.path == ("start",) and ns.prompt_file:
            from ..core import units
            # Read on the invoking host before explicit or automatic routing.
            ns.prompt = units._read_prompt(ns.prompt_file)
            ns.prompt_file = None
        if spec.path == ("runtimes", "sign-in") and ns.code is not None:
            from .. import runtimes
            runtimes.get(ns.runtime).sign_in_input(ns.code)
        _target_host(ctx, spec, ns)
        _decision_host(ctx, spec, ns)
        if spec.path == ("send",):
            from ..core import attachments
            attachments._prepare(ctx, ns)
        if getattr(ns, "host", None) == "all" and getattr(ns, "aggregate_fields", None):
            return _aggregate(ctx, spec, ns), None
        remote = _route(ctx, spec, ns, _forward_argv(spec, ns))
        if remote is not None:
            return remote, remote.data if spec.path == ("attach",) else None
        fn = resolve_handler(spec)
        if fn is None:
            raise _not_implemented(spec)
        if spec.path == ("_host", "apply") and ctx.stdin is not None:
            payload = ctx.stdin.read()
            try:
                document = json.loads(payload)
            except (ValueError, UnicodeError) as exc:
                raise errors.usage("invalid host document JSON", "config_invalid") from exc
            if isinstance(document, dict) and "framework_sync" in document:
                from ..framework import loader
                result = loader._receive_sync(document["framework_sync"])
            else:
                ctx.stdin = io.BytesIO(payload)
                result = fn(ctx, ns)
        else:
            result = fn(ctx, ns)
        if spec.path in (("start",), ("lane",)) and isinstance(result, dict) and "unit" in result:
            _launch_permissions(ctx, ns, result)
        if spec.path == ("_host", "apply") and isinstance(result, dict) and result.get("permission_change"):
            from .. import config, inventory
            from ..core import notify, permissions, units
            change = result["permission_change"]
            ctx.set("cfg", config.load())
            ctx.set("host_id", ctx.cfg.self_id)
            ctx.set("host", inventory.get(ctx.cfg, ctx.host_id))
            permissions._apply_pending(ctx, units.list_units(), change["from"], change["to"], change["apply"])
            if change.get("event"):
                notify._deliver_event(ctx.cfg, change["event"])
        data = result
        if spec.path == ("whoami",) and isinstance(data, dict) and data.get("caller", {}).get("kind") == "external":
            data = {**data, "caller": {k: v for k, v in data["caller"].items() if v is not None}}
        if ctx.has("fw"):
            for warning in ctx.fw.warnings:
                ctx.warn(warning["code"], warning["message"], warning.get("hint"))
        return envelope.ok(spec.name, _safe_host(ctx), data, ctx.warnings), result
    except AirshipError as e:
        return envelope.fail(spec.name, _safe_host(ctx), e, ctx.warnings), result
    except (KeyboardInterrupt, BrokenPipeError):
        raise
    except Exception as e:  # a bug: report it as internal with the log path
        log_path = util.log_exception(f"{spec.name}: unexpected {type(e).__name__}")
        err = errors.internal(f"{spec.name} failed unexpectedly: {util.one_line(e)}",
                              details={"log": log_path, "exception": type(e).__name__})
        return envelope.fail(spec.name, _safe_host(ctx), err, ctx.warnings), result
    finally:
        if caller_token is not None:
            transport._caller.reset(caller_token)


def dispatch(argv: list[str], ctx_overrides: dict | None = None) -> Envelope:
    """Run a command in process and return its envelope (no printing). Used by transport for
    local calls. Events go to `ctx_overrides["emit"]` when given."""
    try:
        spec, ns = parse(argv)
    except AirshipError as e:
        return envelope.fail("", IMPLICIT_HOST, e)
    if not spec.envelope and not (ctx_overrides or {}).get("stdout"):
        return envelope.fail(spec.name, IMPLICIT_HOST, errors.usage(
            f"`{spec.name}` does not produce an envelope", "bad_args"))
    ctx = make_ctx(spec, ns, json_mode=True, overrides=ctx_overrides)
    env, _ = _run(spec, ns, ctx, argv)
    if ctx.raw_output is not None and env.ok:
        env.data = ctx.raw_output
    return env


transport.set_local_dispatch(dispatch)


def _guess_command(argv: list[str]) -> str:
    _, rest = _leading_globals_safe(argv)
    spec, _ = catalog.match(rest)
    return spec.name if spec else ""


def _leading_globals_safe(argv: list[str]) -> tuple[dict, list[str]]:
    try:
        return _leading_globals(argv)
    except AirshipError:
        return {}, [a for a in argv if not a.startswith("-")]


def _run_raw(spec: catalog.CommandSpec, ns: argparse.Namespace, json_mode: bool) -> int:
    """Commands outside the envelope (cli.md §8): hook, attach, _move send, _stub-tui."""
    ctx = make_ctx(spec, ns, json_mode=json_mode)
    ctx.stdin = sys.stdin.buffer if spec.reads_stdin else None  # type: ignore[attr-defined]
    ctx.stdout = sys.stdout.buffer  # type: ignore[attr-defined]
    if spec.path == ("hook",):
        # Always exit 0; errors only to logs/airship.log; native JSON (or nothing) on stdout.
        try:
            fn = resolve_handler(spec)
            result = fn(ctx, ns) if fn else None
            if isinstance(result, dict) and result.get("stdout"):
                sys.stdout.write(result["stdout"])
                sys.stdout.flush()
            if getattr(ns, "event", None) == "StatusLine" and isinstance(result, dict):
                if result.get("stderr"):
                    sys.stderr.write(result["stderr"])
                    sys.stderr.flush()
                return result.get("exit_code", 0)
        except BaseException as e:  # noqa: BLE001 - a hook must never fail its runtime
            if isinstance(e, (KeyboardInterrupt, SystemExit)):
                return 0
            util.log_exception(f"hook {getattr(ns, 'runtime', '?')} {getattr(ns, 'event', '?')}")
        return 0
    env, result = _run(spec, ns, ctx)
    if not env.ok:
        envelope.write(env, json_mode, out=sys.stderr if spec.path == ("_move", "send") else None)
        return env.exit_code
    if isinstance(result, dict):
        if "exec" in result:
            spec_exec = result["exec"]
            sys.stdout.flush()
            sys.stderr.flush()
            try:
                os.execvpe(spec_exec["argv"][0], spec_exec["argv"], spec_exec.get("env") or dict(os.environ))
            except OSError as exc:
                err = errors.unreachable(f"cannot attach: {exc}")
                env = envelope.fail(spec.name, _safe_host(ctx), err)
                envelope.write(env, json_mode)
                return env.exit_code
        if "stdout" in result:
            out = result["stdout"]
            if isinstance(out, bytes):
                sys.stdout.buffer.write(out)
            else:
                sys.stdout.write(out)
            sys.stdout.flush()
        return int(result.get("exit", 0))
    return 0


def main(argv: list[str] | None = None) -> int:
    argv = list(sys.argv[1:] if argv is None else argv)
    json_mode = _json_requested(argv)
    try:
        try:
            cfg = config.load()
        except Exception:
            # Keep config failures on the normal command error-reporting path.
            platform.setup_env()
        else:
            platform.setup_env(cfg)
        try:
            spec, ns = parse(argv)
        except AirshipError as e:
            env = envelope.fail(_guess_command(argv), IMPLICIT_HOST, e)
            envelope.write(env, json_mode)
            return env.exit_code
        json_mode = json_mode or bool(getattr(ns, "json", False))
        if not spec.envelope and not (spec.path == ("attach",) and getattr(ns, "dry_run", False)):
            return _run_raw(spec, ns, json_mode)

        holder: dict[str, Ctx] = {}
        frames = text.StatusFrames() if spec.path == ("status",) and not json_mode else None

        def emit(ev: dict) -> None:
            ev.setdefault("ts", util.now())
            if frames is not None:
                frames(ev)
                return
            line = envelope.event(spec.name, _safe_host(holder.get("ctx")), ev)
            envelope.write_event(line, json_mode)

        ctx = make_ctx(spec, ns, json_mode=json_mode, emit=emit)
        holder["ctx"] = ctx
        env, _ = _run(spec, ns, ctx, argv)
        if ctx.raw_output is not None and env.ok:
            raw = ctx.raw_output if isinstance(ctx.raw_output, str) else envelope.dumps(ctx.raw_output)
            sys.stdout.write(raw.rstrip("\n") + "\n")
            sys.stdout.flush()
            return 0
        if not env.ok and not json_mode and env.data is not None and spec.name in text.RENDER_ON_FAIL:
            # Reports (doctor, tour, move check) stay readable when their verdict fails.
            body = text.render(spec.name, env.data, verbose=ctx.verbose)
            if body:
                sys.stdout.write(body.rstrip("\n") + "\n")
                sys.stdout.flush()
        envelope.write(env, json_mode, lambda data: text.render(spec.name, data, verbose=ctx.verbose, quiet=ctx.quiet),
                       quiet=ctx.quiet)
        return env.exit_code
    except KeyboardInterrupt:
        return 130
    except BrokenPipeError:
        try:
            sys.stdout = open(os.devnull, "w")
        except OSError:
            pass
        return 0 if 'spec' in locals() and spec.path == ("transcript",) else 1


def cmd_version(ctx: Ctx, a: argparse.Namespace) -> dict:
    return {
        "version": VERSION,
        "schema": SCHEMA,
        "framework_api": FRAMEWORK_API,
        "move_api": MOVE_API,
        "python": _platform.python_version(),
        "platform": sys.platform,
        "zipapp": paths.running_zipapp() is not None,
    }
