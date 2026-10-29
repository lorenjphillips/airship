"""Human renderers for text mode (not a contract; JSON is).

`RENDERERS` maps a command name to `fn(data) -> str`; `render(command, data, verbose=…, quiet=…)`
falls back to a generic key/value rendering. `QUIET` holds the one-line summaries `-q` prints
for write commands, and `RENDER_ON_FAIL` names the report commands whose data is still shown
when their verdict fails the envelope.
"""

from __future__ import annotations

import json
from typing import Any, Callable

Renderer = Callable[[Any], str]

# Keys whose string lists are argv-like and read best joined with spaces.
_ARGV_KEYS = {"undo", "command", "argv", "attach", "hint_command"}


def _scalar(v: Any) -> bool:
    return isinstance(v, (str, int, float, bool)) or v is None


def _one_per_line(items: list, key: str) -> bool:
    """Scalar lists that read better as bullets: long ones and path lists (argv-like keys never)."""
    return key not in _ARGV_KEYS and (len(items) > 6 or any(isinstance(x, str) and "/" in x for x in items))


def _generic(data: Any, indent: int = 0, key: str = "") -> str:
    pad = "  " * indent
    if data is None:
        return pad + "-"
    if isinstance(data, str):
        return pad + (data if data else "(none)")
    if isinstance(data, (int, float, bool)):
        return pad + json.dumps(data)
    if isinstance(data, list):
        if not data:
            return pad + "(none)"
        if all(_scalar(x) for x in data):
            if key in _ARGV_KEYS:
                return pad + " ".join("-" if x is None else str(x) for x in data)
            if _one_per_line(data, key):
                return "\n".join(pad + "- " + ("-" if x is None else str(x)) for x in data)
            return pad + ", ".join("-" if x is None else str(x) for x in data)
        out = []
        for item in data:
            body = _generic(item, 0)
            lines = body.splitlines() or [""]
            out.append(pad + "- " + lines[0])
            out.extend(pad + "  " + line for line in lines[1:])
        return "\n".join(out)
    if isinstance(data, dict):
        if not data:
            return pad + "(none)"
        lines = []
        for k, v in data.items():
            if isinstance(v, (dict, list)) and v and not (isinstance(v, list) and all(_scalar(x) for x in v)
                                                        and not _one_per_line(v, str(k))):
                lines.append(f"{pad}{k}:")
                lines.append(_generic(v, indent + 1, str(k)))
            else:
                lines.append(f"{pad}{k}: {_generic(v, 0, str(k))}")
        return "\n".join(lines)
    return pad + str(data)


def _version(d: dict) -> str:
    return f"airship {d.get('version')} ({d.get('schema')}, python {d.get('python')})"


def _agent_safe(row: dict) -> bool:
    if "agent_safe" in row:
        return bool(row["agent_safe"])
    from .catalog import find
    spec = find(row.get("path", []))
    return spec.agent_safe if spec is not None else True


def _commands(d: dict) -> str:
    from .catalog import GROUPS
    if "unit" in d:
        return "\n".join(f"/{c['name']:<24} {c['description']} [{c['source']}; {c['behavior']}]" for c in d.get("commands", [])) or "No commands available"
    by_group: dict[str, list[dict]] = {}
    for c in d.get("commands", []):
        by_group.setdefault(c.get("group", ""), []).append(c)
    out = []
    marked = False
    for name, title in GROUPS:
        cmds = by_group.get(name)
        if not cmds:
            continue
        out.append(title)
        for c in cmds:
            mark = "" if _agent_safe(c) else "  *"
            marked = marked or bool(mark)
            out.append(f"  {' '.join(c['path']):<22} {c.get('summary', '')}{mark}")
        out.append("")
    legend = "* not agent_safe. " if marked else ""
    out.append(legend + "`airship help <command>` for flags; `--json` for the catalog.")
    return "\n".join(out)


def _help(d: dict) -> str:
    if "command" in d:
        from .catalog import build_parser, find
        spec = find(d["command"]["path"])
        if spec is not None:
            return build_parser(spec).format_help().replace(
                build_parser(spec).format_usage(), "usage: " + d["command"]["usage"] + "\n", 1)
    return _commands(d)


def _schema(d: dict) -> str:
    if "schemas" in d and len(d) == 1:
        return "\n".join(d["schemas"])
    return json.dumps(d, indent=2)


def _guide(d: dict) -> str:
    return d.get("text", "")


RENDERERS: dict[str, Renderer] = {
    "framework show": lambda d: d["brief"] if "brief" in d else _generic(d),
    "version": _version,
    "commands": _commands,
    "unit-commands": _commands,
    "help": _help,
    "schema": _schema,
    "guide": _guide,
}

# One-line summaries for `-q` on write commands (falls back to the first rendered line).
QUIET: dict[str, Renderer] = {}

# Report commands whose data is rendered even when the verdict fails the envelope.
RENDER_ON_FAIL: frozenset[str] = frozenset({"doctor", "tour", "move check", "framework validate", "host check"})

_VERBOSE: dict[str, Renderer] = {}


def render(command: str, data: Any, *, verbose: bool = False, quiet: bool = False) -> str:
    """Text for one command's data. `verbose` shows passing rows and sources; `quiet` keeps the
    essential line of a write command."""
    if quiet and command in QUIET:
        try:
            line = QUIET[command](data)
            if line:
                return line
        except Exception:
            pass
    fn = (_VERBOSE.get(command) if verbose else None) or RENDERERS.get(command)
    if fn is not None:
        try:
            out = fn(data)
        except Exception:
            out = _generic(data)
    else:
        out = _generic(data)
    if quiet and out:
        return out.splitlines()[0]
    return out


def _permission(value):
    mode = value.get("mode", "ask") if isinstance(value, dict) else value or "ask"
    label = {"ask": "asks first", "auto": "auto-review", "unattended": "FULL ACCESS"}.get(mode, mode)
    return label + (" (read-only)" if isinstance(value, dict) and value.get("read_only") else "")


def _logged_in(value):
    return {True: "yes", False: "no", None: "unknown"}.get(value, str(value))


def _units(d):
    rows = []
    for u in d.get("units", []):
        model = "·".join(str(v) for v in (u.get("model") or "default", u.get("effort")) if v)
        context = str(u.get("ctx_tokens") or "-")
        if u.get("ctx_limit"):
            context += "/" + str(u["ctx_limit"])
        chips = " · ".join(c.get("text", "") for c in (u.get("framework") or {}).get("chips", []))
        move = u.get("move")
        activity = "moving → " + str(move.get("peer", "?")) if move else u.get("activity", "unknown")
        if move and move.get("state") in ("rolled_back", "frozen", "release_pending"):
            reason = (move.get("error") or {}).get("message")
            activity = u.get("activity", "unknown") + " · move failed"
            if reason:
                activity += ": " + reason
        rows.append("  ".join(str(x) for x in (u.get("host", ""), u.get("name", ""), u.get("role", ""),
                    u.get("runtime") or "command", activity, model, context,
                    _permission(u["permissions"]) if u.get("permissions") else "", chips) if x))
    for row in d.get("other", []):
        runtime = row.get("runtime") or row.get("command", "")
        rows.append(f"{row.get('id', '')}  {runtime}  {row.get('activity', '')}  {row.get('cwd', '')}")
    return "\n".join(rows) or "No units."


def _status(d):
    out = []
    for host in d.get("hosts", []):
        if not host.get("reachable", True):
            out.append(f"{host.get('id')}: unreachable — {(host.get('error') or {}).get('message', '')}")
            continue
        if host.get("error"):
            out.append(f"{host.get('id')}: failed — {host['error'].get('message', '')}")
            continue
        mode = (host.get("permissions") or {}).get("mode", "ask")
        if mode != "ask":
            explanation = "agents run commands without asking and without a sandbox" if mode == "unattended" else "the runtime reviewer decides routine actions"
            out.append(f"! {host.get('id')}: {_permission(mode)} — {explanation} (airship host set {host.get('id')} --permissions ask)")
        capacity = host.get("capacity", {})
        out.append(f"{host.get('id')} ({host.get('label', '')}) · {_permission(host.get('permissions'))} · "
                   f"{capacity.get('used', 0)}/{capacity.get('slots', '?')} slots")
        if host.get("tmux", {}).get("server", {}).get("services_pending"):
            out.append("  Service update pending: run airship init on this host after the managed tmux server stops.")
        if host.get("units") or host.get("other"):
            out.append(_units(host))
        if host.get("decisions"):
            out.append(_decisions(host))
    return "\n".join(out) or "No hosts."


def status_frame(hosts: list[dict]) -> str:
    """One `status --watch` frame in text mode (the host table for the rows received so far)."""
    return _status({"hosts": hosts})


class StatusFrames:
    """Text-mode `status --watch`: turn the event stream into redrawn host tables. On a TTY each
    frame clears the screen; otherwise frames are `--- <time>` separated. Beats are silent."""

    def __init__(self, out=None, clock=None):
        import sys
        import time
        self.rows: dict[str, dict] = {}
        self.out = out or sys.stdout
        self.clock = clock or (lambda: time.strftime("%H:%M:%S"))
        self.tty = bool(getattr(self.out, "isatty", lambda: False)())

    def __call__(self, event: dict) -> None:
        kind = event.get("type")
        if kind == "host" and isinstance(event.get("data"), dict):
            self.rows[event["host"]] = event["data"]
        elif kind == "host_error":
            error = event.get("error") or {}
            self.rows[event["host"]] = {"id": event["host"], "reachable": error.get("kind", "unreachable") != "unreachable", "error": error}
        else:
            return
        body = status_frame(list(self.rows.values()))
        stamp = self.clock()
        if self.tty:
            self.out.write(f"\x1b[2J\x1b[Hairship status · {stamp} (Ctrl-C to stop)\n{body}\n")
        else:
            self.out.write(f"--- {stamp}\n{body}\n")
        self.out.flush()


def _decisions(d):
    rows = d.get("decisions", [d["decision"]] if "decision" in d else [])
    return "\n".join(f"{r.get('id')}  {r.get('status')}  {r.get('question')}\n  recommend: {r.get('recommendation')}"
                     + ("\n  answer: " + r["answer"] if r.get("answer") is not None else "")
                     + ("\n  " + r["delivery_hint"] if r.get("delivery_hint") else "") for r in rows) or "No decisions."


def _peek(d):
    return d.get("screen", d.get("text", "\n".join(d.get("lines", []))))


def _unit_name(unit: dict) -> str:
    return unit.get("id") or ":".join(str(v) for v in (unit.get("host"), unit.get("name")) if v)


def _launched(d):
    unit = d.get("unit", d)
    if not isinstance(unit, dict):
        return _generic(d)
    name = _unit_name(unit)
    verb = "would launch" if d.get("dry_run") else "launched"
    line = f"{verb} {name} · {unit.get('runtime') or 'command'} · {_permission(unit.get('permissions', unit.get('permission')))}"
    if d.get("dry_run"):
        rows = d.get("preflight") or []
        for check in rows:
            line += f"\n  {check.get('level')}: {check.get('title')}"
            if check.get("detail"):
                line += "\n    " + str(check["detail"])
            if check.get("remedy") and check.get("level") != "pass":
                line += "\n    remedy: " + check["remedy"]
        if any(c.get("level") == "fail" for c in rows):
            line += "\nplan: would not start (fix the failing checks first)"
        return line
    policy = d.get("permissions") or {}
    if (unit.get("role") == "orchestrator" or policy.get("recommended")) and policy.get("mode") != "unattended":
        line += "\n" + policy.get("explanation", "")
        if policy.get("undo"):
            line += "\n" + policy["undo"]
    return line


def _check_rows(checks, *, show_pass=True, indent="  "):
    lines = []
    for check in checks:
        if check.get("level") == "pass" and not show_pass:
            continue
        lines.append(f"{indent}{check.get('level')}: {check.get('title')}")
        if check.get("detail"):
            lines.append(indent + "  " + str(check["detail"]))
        if check.get("remedy") and check.get("level") != "pass":
            lines.append(indent + "  remedy: " + check["remedy"])
    return lines


def _checks(d):
    lines = ["verdict: " + d.get("verdict", "unknown")]
    lines.extend(_check_rows(d.get("checks", [])))
    return "\n".join(lines)


def _doctor(d, verbose=False):
    checks = d.get("checks", [])
    problems = [c for c in checks if c.get("level") in ("fail", "warn")]
    head = "doctor: ok" if d.get("verdict") == "ok" else f"doctor: {d.get('verdict')} ({len(problems)} problem(s))"
    if not verbose and d.get("verdict") == "ok":
        passed = sum(1 for c in checks if c.get("level") == "pass")
        head += f" · {passed} check(s) passed (-v lists them)"
    lines = [head]
    lines.extend(_check_rows(checks, show_pass=verbose))
    return "\n".join(lines)


def _move_check(d):
    lines = [f"verdict: {d.get('verdict', 'unknown')} · {d.get('unit', '?')} → {d.get('to') or 'no destination'}"]
    headline = (d.get("hosts") or {}).get(d.get("to"), {}).get("headline") if d.get("to") else None
    if headline:
        lines.append("  " + str(headline))
    lines.append("source:")
    lines.extend(_check_rows((d.get("source") or {}).get("checks", [])) or ["  (no checks)"])
    for host, row in (d.get("hosts") or {}).items():
        lines.append(f"dest {host}: {row.get('verdict', '?')}" + (f" — {row['headline']}" if row.get("headline") else ""))
        lines.extend(_check_rows(row.get("checks", []), indent="    "))
    if d.get("considered"):
        lines.append("considered: " + ", ".join(f"{c['host']} ({c['verdict']})" for c in d["considered"]))
    return "\n".join(lines)


def _init(d):
    sched = d.get("scheduler") or {}
    perms = d.get("permissions") or {}
    scheduler = sched.get("backend") if sched.get("installed") else "not installed"
    label = "Full Access" if perms.get("mode") == "unattended" else str(perms.get("label", perms.get("mode", "ask"))).lower()
    lines = [f"Initialized {d.get('home')} · framework {d.get('framework')} · {label}"
             f" · scheduler {scheduler}"]
    service = (d.get("server") or {}).get("service")
    if service:
        lines.append(f"tmux service: {service}")
    outside = d.get("files_outside_home") or []
    if outside:
        lines.append("files outside home: " + ", ".join(outside))
    if d.get("message"):
        lines.append(d["message"])
    lines.append("Next: airship doctor, then airship tour (airship uninstall reverses every file written)")
    return "\n".join(lines)


def _uninstall(d):
    lines = []
    for host, row in (d.get("hosts") or {}).items():
        lines.append(f"{host}:")
        lines.append("  removed: " + (", ".join(str(p) for p in row.get("removed", [])) or "nothing"))
        kept = row.get("kept") or []
        if kept:
            lines.append("  kept:")
            for k in kept:
                moved = f" (moved to {k['moved_to']})" if k.get("moved_to") else ""
                lines.append(f"    {k.get('path')}: {k.get('reason', '')}{moved}")
        else:
            lines.append("  kept: none")
        if row.get("stopped_units"):
            lines.append("  stopped units: " + ", ".join(row["stopped_units"]))
    if d.get("unreachable"):
        lines.append("unreachable: " + ", ".join(d["unreachable"]))
    return "\n".join(lines) or _generic(d)


def _tour(d):
    steps = d.get("steps") or []
    lines = []
    for step in steps:
        mark = "ok" if step.get("ok") else "fail"
        lines.append(f"{mark}: {step.get('name')} ({step.get('ms', 0)} ms)" + (f" — {step['detail']}" if step.get("detail") and not step.get("ok") else ""))
    total = sum(int(s.get("ms", 0)) for s in steps) / 1000
    if steps and all(s.get("ok") for s in steps):
        lines.append(f"tour passed in {total:.1f}s" if steps[0].get("name") != "plan" else "tour plan: " + str(steps[0].get("detail", "")))
    elif steps:
        lines.append(f"tour failed after {total:.1f}s")
    if d.get("kept"):
        lines.append("kept: " + ", ".join(d["kept"]))
    return "\n".join(lines)


def _models_defaults(d):
    lines = []
    roles = d.get("role_runtimes") or {}
    if roles:
        lines.append("role runtimes: " + ", ".join(f"{r} → {rt}" for r, rt in roles.items()))
    lines.append(f"{'runtime':<8} {'role':<13} {'model':<28} {'effort':<8} {'ctx limit':<12} source")
    for runtime, by_role in (d.get("runtimes") or {}).items():
        for role, row in by_role.items():
            limit = row.get("ctx_limit")
            ctx = f"{limit}/{row.get('ctx_window')}" if limit and row.get("ctx_window") else str(limit or "native")
            src = row.get("model_source") or (row.get("sources") or {}).get("model", "")
            lines.append(f"{runtime:<8} {role:<13} {str(row.get('model') or 'runtime default'):<28} {str(row.get('effort') or '-'):<8} {ctx:<12} {src}")
    for runtime, problem in (d.get("problems") or {}).items():
        lines.append(f"{runtime}: {problem}")
    if d.get("changed"):
        lines.insert(0, _models_changed(d))
    return "\n".join(lines)


def _models_changed(d):
    return "set " + ", ".join(f"{k}={'auto' if v is None else v}" for k, v in (d.get("changed") or {}).items())


def _models_ls(d):
    lines = []
    for host in d.get("hosts", []):
        for name, rt in (host.get("runtimes") or {}).items():
            installed = "installed" if rt.get("installed") else "not installed"
            lines.append(f"{host.get('id')} {name} {rt.get('version') or ''} · {installed} · logged in: {_logged_in(rt.get('logged_in'))}")
            models = rt.get("models") or []
            for m in models:
                window = f" · window {m['window']}" if m.get("window") else ""
                lines.append(f"  {m.get('id')}{window}")
            if not models and rt.get("installed"):
                remedy = rt.get("remedy") or f"log in to {name}"
                lines.append(f"  note: no models discovered; {remedy}, then airship models ls --refresh")
            elif not models:
                lines.append(f"  note: {rt.get('remedy') or 'install ' + name}")
    return "\n".join(lines) or "No runtimes."


def _runtimes_ls(d):
    lines = []
    for rt in d.get("runtimes", []):
        installed = "installed" if rt.get("installed") else "not installed"
        line = f"{rt.get('name')} {rt.get('version') or ''} · {installed} · logged in: {_logged_in(rt.get('logged_in'))}"
        if rt.get("permission_modes"):
            line += " · permissions: " + ", ".join("Full Access" if mode == "unattended" else mode for mode in rt["permission_modes"])
        lines.append(line)
        if rt.get("remedy"):
            lines.append("  remedy: " + rt["remedy"])
    return "\n".join(lines) or "No runtimes."


def _per_runtime(mapping):
    pairs = [f"{k}={v}" for k, v in sorted((mapping or {}).items()) if v]
    return ", ".join(pairs) or "unset"


def _tiers(d):
    lines = [f"default: {d.get('default') or '-'}"]
    for row in d.get("tiers", []):
        lines.append(f"- {row.get('name')}: {row.get('use', '')}")
        lines.append(f"    effort {_per_runtime(row.get('effort'))}; model {_per_runtime(row.get('model'))}")
    return "\n".join(lines)


def _roles(rows):
    lines = []
    for r in rows:
        ref = r.get("ref") or {}
        takes = f" <{ref.get('help') or ref.get('type')}>" if ref.get("type") not in (None, "none") else ""
        flags = " ".join(f"--{f.get('name')}" for f in r.get("flags") or [])
        lines.append(f"- {r.get('name')}{takes} ({r.get('kind')}, {r.get('runtime') or 'runtime default'}): {r.get('summary', '')}")
        extra = [f"tier {r['default_tier']}" if r.get("default_tier") else "", f"weight {r['weight']}" if r.get("weight") else "",
                 f"flags {flags}" if flags else "", "needs Full Access" if r.get("requires_unattended") == "yes" else ""]
        extra = [e for e in extra if e]
        if extra:
            lines.append("    " + "; ".join(extra))
    return lines


def _role_ls(d):
    return "\n".join(_roles(d.get("roles", []))) or "No framework roles. Use `airship lane run`."


def _framework_describe(d):
    lines = [f"framework: {d.get('identity')} ({d.get('source')})" + (f", extends {d['extends']}" if d.get("extends") else "")]
    lines.append("roles:")
    lines.extend(_roles(d.get("roles", [])) or ["  (none)"])
    lines.append("tiers:")
    for row in d.get("tiers", []):
        lines.append(f"- {row.get('name')}: {row.get('use', '')}; effort {_per_runtime(row.get('effort'))}; model {_per_runtime(row.get('model'))}")
    if d.get("settings"):
        lines.append("settings:")
        for s in d["settings"]:
            choices = ""
            if s.get("enum"):
                choices = " [" + "|".join(map(str, s["enum"])) + "]"
            elif s.get("minimum") is not None or s.get("maximum") is not None:
                choices = f" [{s.get('minimum', '')}..{s.get('maximum', '')}]"
            lines.append(f"- {s.get('key')} = {s.get('value')}{choices}: {s.get('description', '')}")
    if d.get("ticks"):
        lines.append("ticks: " + ", ".join(f"{t.get('id')} every {t.get('every_minutes')}m" + ("" if t.get("enabled", True) else " (off)") for t in d["ticks"]))
    for w in d.get("warnings") or []:
        lines.append(f"warning: {w.get('message', w) if isinstance(w, dict) else w}")
    return "\n".join(lines)


def _history_ls(d):
    lines = []
    for r in d.get("records", []):
        lines.append(f"{r.get('id')}  {r.get('host', '')}:{r.get('name', '')}  {r.get('role', '')}  {r.get('runtime') or 'command'}  {r.get('ended_reason') or r.get('reason') or ''}")
    return "\n".join(lines) or "No history."


def _host_set(d):
    if "host" in d and "from" not in d:
        return _generic(d)
    before, after = ("Full Access" if d.get(key) == "unattended" else d.get(key) for key in ("from", "to"))
    lines = [f"{d.get('host')}: {before} → {after} (apply: {d.get('apply')})"]
    for key in ("will_restart", "cleared", "unchanged", "skipped"):
        if d.get(key):
            lines.append(f"  {key.replace('_', ' ')}: " + ", ".join(d[key]))
    for row in d.get("degraded") or []:
        lines.append(f"  degraded: {row.get('unit')} → {row.get('fallback')} ({row.get('reason', '')})")
    if d.get("undo"):
        lines.append("  undo: " + " ".join(d["undo"]))
    return "\n".join(lines)


def _rename_line(d):
    unit = d.get("unit") or {}
    old = d.get("renamed_from")
    return f"renamed {old} → {_unit_name(unit)}" if old else f"unit {_unit_name(unit)}"


def _human_bytes(n):
    size = float(n)
    for unit in ("B", "KB", "MB"):
        if size < 1024:
            return f"{int(size)} {unit}" if unit == "B" else f"{size:.1f} {unit}"
        size /= 1024
    return f"{size:.1f} GB"


def _upload(d):
    if d.get("paths") or d.get("bytes") is None:
        return "\n".join(d.get("paths") or [])
    names = d.get("names") or []
    n = len(names)
    head = f"would send {n} file{'' if n == 1 else 's'}, {_human_bytes(d['bytes'])} to {d.get('host')}"
    return "\n".join([head, *names])


def _close_line(d):
    h = d.get("history") or {}
    return f"closed {h.get('name') or h.get('id') or ''}".rstrip()


RENDERERS.update({"status": _status, "ls": _units, "lane ls": _units,
                  "decisions ls": _decisions, "decisions get": _decisions, "decisions resolve": _decisions,
                  "peek": _peek, "start": _launched, "lane": _launched, "lane run": _launched,
                  "doctor": _doctor, "framework validate": _checks, "move check": _move_check,
                  "init": _init, "uninstall": _uninstall, "tour": _tour,
                  "models defaults": _models_defaults, "models use": _models_defaults,
                  "models ctx": _models_defaults, "models ls": _models_ls, "runtimes ls": _runtimes_ls,
                  "tiers ls": _tiers, "role ls": _role_ls, "framework describe": _framework_describe,
                  "history ls": _history_ls, "host set": _host_set,
                  "upload": _upload})
_VERBOSE.update({"doctor": lambda d: _doctor(d, verbose=True)})
QUIET.update({"models use": _models_changed, "models ctx": _models_changed,
              "rename": _rename_line, "close": _close_line,
              "start": lambda d: _unit_name(d.get("unit") or {}), "lane": lambda d: _unit_name(d.get("unit") or {}),
              "init": lambda d: f"Initialized {d.get('home')}"})


RENDERERS["host setup-prompt"] = lambda data: data.get("prompt", "")


def _usage(data):
    from datetime import datetime
    from .. import util
    lines = []
    for host in data.get("hosts", []):
        tokens = host.get("tokens")
        spend = f"{tokens:,}" if tokens is not None else "unknown"
        completeness = "" if host.get("tokens_complete") else " (partial)"
        lines.append(f"{host.get('id')} · Airship tokens: {spend}{completeness} · retained sessions")
        for account in host.get("accounts", []):
            lines.append(f"  {account.get('runtime')} · {account.get('account') or 'account unknown'} · plan: {account.get('plan') or 'unknown'}")
            windows = account.get("windows") or []
            if not windows:
                lines.append("    Plan limits unknown · no local limit snapshot")
            for window in windows:
                percent = window.get("used_percent")
                amount = f"{percent:g}% used" if percent is not None else "usage unknown"
                reset = window.get("resets_at")
                reset_text = "reset unknown"
                if reset is not None:
                    remaining = reset - util.now()
                    absolute = datetime.fromtimestamp(reset).astimezone().strftime("%a %d %b %H:%M")
                    reset_text = f"resets in {_usage_duration(remaining)} ({absolute})" if remaining > 0 else "reset passed; awaiting new snapshot"
                state = window.get("state")
                suffix = f" · {state}" if state not in (None, "fresh") else ""
                lines.append(f"    {_usage_window_label(window.get('window_minutes'))} · {amount} · {reset_text}{suffix}")
        for unit in host.get("units", []):
            tokens = unit.get("tokens")
            lines.append(f"  {unit.get('unit')} · {unit.get('runtime')}: {tokens if tokens is not None else 'unknown'} tokens")
    return "\n".join(lines)


def _usage_window_label(minutes):
    if not minutes:
        return "Limit"
    minutes = int(minutes)
    if minutes == 10080:
        return "Weekly"
    if minutes == 1440:
        return "Daily"
    if minutes % 1440 == 0:
        return f"{minutes // 1440}-day"
    if minutes % 60 == 0:
        return f"{minutes // 60}-hour"
    return f"{minutes}-minute"


def _usage_duration(seconds):
    minutes = max(1, int(seconds // 60))
    days, minutes = divmod(minutes, 1440)
    hours, minutes = divmod(minutes, 60)
    if days:
        return f"{days}d {hours}h"
    if hours:
        return f"{hours}h {minutes}m"
    return f"{minutes}m"


RENDERERS["usage"] = _usage


def _search(data):
    lines = [f"{r['host']}:{r['unit']} · {r['session_id']} · {r['event_id']}\n  {r['snippet']}" for r in data.get('results', [])]
    if not data.get('complete', True):
        lines.append('Indexing history; continue with --before.')
    elif not lines:
        lines.append('No matches.')
    lines.extend(data.get('warnings', []))
    if data.get('before'):
        lines.append('Next: --before ' + data['before'])
    return "\n".join(lines)


RENDERERS['search'] = _search
