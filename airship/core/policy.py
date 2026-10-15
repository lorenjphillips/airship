"""Caller identity and authority (cli.md §4)."""
from __future__ import annotations


import json
import os
from typing import TYPE_CHECKING

from .. import errors, paths, store, util
from ..model import ASK_LABEL_RE, FORGERY_RE, PERMISSION_LABELS, ROLE_PRESETS, Caller, Caps
from .notify import _conf, _self_id

if TYPE_CHECKING:
    import argparse
    from ..context import Ctx


def _environment(key: str) -> str | None:
    return os.environ.get(key)


def caller(cfg=None) -> Caller:
    from ..host import procs, tmux
    from . import state
    host = _self_id(cfg)
    client = os.environ.get("AIRSHIP_CLIENT", "cli")
    client = client if client in ("cli", "app") else "cli"
    external = Caller(host=host, client=client, ssh_client=os.environ.get("SSH_CLIENT"))
    try:
        external.tty = os.ttyname(0) if os.isatty(0) else None
    except OSError:
        pass
    hint = os.environ.get("AIRSHIP_UNIT")

    def identified(name, source, row=None):
        st = state.get(name) or {}
        if hint and hint != name:
            util.log(f"caller hint {hint!r} disagrees with {source} identity {name!r}")
        role = st.get("role") or (row.tags.get("role") if row else None)
        caps = Caps.from_json(st["caps"]) if st.get("caps") else ROLE_PRESETS.get(role, Caps())
        return Caller(kind="unit", host=host, unit=name, role=role,
                      caps=caps, source=source,
                      server=row.server if row else st.get("server"),
                      pane=row.pane_id if row else st.get("pane_id"),
                      tty=external.tty, ssh_client=external.ssh_client, client=client)

    local = external
    socket = os.environ.get("TMUX", "").split(",")[0]
    pane = os.environ.get("TMUX_PANE")
    if socket and pane:
        try:
            server = tmux.ForeignServer("caller", socket)
            name = server.show_option(pane, "@airship_unit").strip()
            if name:
                local = identified(name, "pane", server.pane(pane))
        except Exception as e:
            util.log(f"caller pane lookup: {e}")
    if not local.managed:
        try:
            rows = tmux.managed(cfg).panes()
            for server in tmux.watched(cfg):
                rows.extend(server.panes())
            ancestors = set(procs.ancestors(os.getpid(), procs.proc_table()))
            for row in rows:
                if row.unit and row.pane_pid in ancestors:
                    local = identified(row.unit, "ancestry", row)
                    break
            if not local.managed and hint:
                for row in rows:
                    if row.unit == hint and not row.pane_dead:
                        local = identified(hint, "env", row)
                        break
        except Exception as e:
            util.log(f"caller ancestry lookup: {e}")
    if os.environ.get("AIRSHIP_FORWARDED") == "1":
        try:
            value = json.loads(os.environ.get("AIRSHIP_CALLER", "{}"))
            if not isinstance(value, dict) or value.get("kind") not in ("unit", "external"):
                raise ValueError("invalid forwarded caller")
            forwarded = Caller.from_json(value)
            if not local.managed:
                forwarded.source = "forwarded"
                return forwarded
            if forwarded.managed and (ROLE_PRESETS.get(forwarded.role, Caps()).oneshot or (forwarded.caps or Caps()).oneshot or
                                      (local.caps or Caps()).inbox and not (forwarded.caps or Caps()).inbox):
                forwarded.source = "forwarded"
                return forwarded
        except (ValueError, TypeError, AttributeError):
            # An invalid forwarded identity must never acquire operator authority.
            return Caller(kind="unit", host=host, source="forwarded", client=client)
    return local


def require_operator(ctx, flag: bool) -> None:
    if ctx.caller.managed:
        audit(ctx, ctx.command, {}, "operator_only")
        raise errors.refused("this action is operator only", "operator_only")
    if not flag:
        audit(ctx, ctx.command, {}, "operator_flag_required")
        raise errors.usage("this action requires --operator", "operator_flag_required",
                           hint="add --operator (humans only; agents must not answer decisions)")


def asker_for(ctx, as_label: str | None) -> dict:
    c = ctx.caller
    caps = c.caps or Caps()
    if c.managed and (ROLE_PRESETS.get(c.role, Caps()).oneshot or caps.oneshot):
        raise errors.refused("this unit cannot ask; report the blocker to its parent", "lane_cannot_ask")
    if c.managed and caps.inbox:
        if as_label:
            ctx.warn("as_ignored", "--as is ignored for an inbox unit")
        return {"kind": "unit", "unit": c.unit}
    if not as_label:
        raise errors.usage("outside callers must supply --as", "as_required",
                           hint="add --as <label> to identify the caller")
    if not ASK_LABEL_RE.fullmatch(as_label):
        raise errors.usage("invalid asker label", "invalid_name")
    return {"kind": "external", "label": as_label, "caller_host": c.host,
            "via_unit": c.unit if c.managed else None}


def forbid_forgery(text: str, *, field: str = "text") -> None:
    if FORGERY_RE.search(" ".join(text.split())):
        raise errors.refused(f"{field} contains a reserved answer prefix", "answer_forgery",
                             hint="remove the [answer …] prefix; only airship answer writes it")


def audit(ctx, command: str, args: dict, result: str) -> None:
    record = {"ts": util.now(), "command": command, "args": args, "caller": ctx.caller.to_json(),
              "host": ctx.host_id, "result": result}
    for key in ("from", "to"):
        if key in args:
            record[key] = args[key]
    store.append_jsonl(paths.audit_file(), record)


def cmd_whoami(ctx: Ctx, a: argparse.Namespace) -> dict:
    c = ctx.caller
    caps = c.caps or Caps()
    lane = ROLE_PRESETS.get(c.role, Caps()).oneshot or caps.oneshot
    mode = _conf(ctx.cfg, "permissions.mode", "ask", host=ctx.host_id)
    return {"caller": c.to_json(), "caps": caps.public(),
            "may": {"ask": c.managed and caps.inbox and not lane,
                    "ask_as": not caps.inbox and not lane,
                    "answer": False if c.managed else "with --operator", "start": True,
                    "send": True, "move": True, "change_permissions": not c.managed},
            "host": {"id": ctx.host_id, "permissions": {"mode": mode, "label": PERMISSION_LABELS[mode]}},
            "framework": {"identity": ctx.fw.identity, "warnings": ctx.fw.warnings},
            "guide": "airship guide --for " + ("orchestrator" if caps.inbox else "lane" if caps.oneshot else "external")}


def cmd_repo_ls(ctx: Ctx, a: argparse.Namespace) -> dict:
    from ..repo import checkout
    from ..repo.git import _try
    trusted = {row["path"]: {**row, "trusted": True} for row in checkout.trust_list()}
    for repo in (store.read_json(paths.repos_index(), {}) or {}).get("repos", []):
        for path in repo.get("paths", []):
            trusted.setdefault(path, {"path": path, "identity": repo.get("identity"),
                                      "trusted": False, "trusted_at": None})
    for path, row in trusted.items():
        row["branch"] = _try(path, "symbolic-ref", "--short", "HEAD")
    return {"repos": list(trusted.values())}


def cmd_repo_trust(ctx: Ctx, a: argparse.Namespace) -> dict:
    from ..repo import checkout
    require_operator(ctx, bool(a.operator))
    result = checkout.trust(a.dir)
    audit(ctx, "repo trust", {"path": a.dir}, "ok")
    return {"repos": [{**result, "trusted": True}]}


def cmd_repo_untrust(ctx: Ctx, a: argparse.Namespace) -> dict:
    from ..repo import checkout
    removed = checkout.untrust(a.dir)
    audit(ctx, "repo untrust", {"path": a.dir}, "ok")
    return {"repos": [{"path": a.dir, "trusted": False, "removed": removed}]}
