"""Versioned outbox operations. Unit state and delivery share the same lock."""
from __future__ import annotations

from typing import TYPE_CHECKING

if TYPE_CHECKING:
    import argparse
    from ..context import Ctx

from .. import errors, paths, store
from . import delivery, policy, state


def _snapshot(st):
    return {"revision": st.get("queue_revision", 0),
            "messages": [delivery._queue_entry(item, i) for i, item in enumerate(st.get("outbox") or [])]
            + list(st.get("queue_delivered") or [])}


def cmd_queue(ctx: Ctx, a: argparse.Namespace) -> dict:
    u = delivery._unit(a.target)
    with store.locked(store.lock_path(paths.unit_state(u.name))):
        st = state.get(u.name) or {}
        snapshot = _snapshot(st)
        if a.action == "ls":
            return {"unit": u.id, **snapshot}
        if st.get("move"):
            raise errors.not_ready("unit is moving", "unit_moving")
        messages = snapshot["messages"]
        pending = [m for m in messages if m["status"] != "delivered"]
        if a.action == "reorder":
            if any(m["status"] != "pending" for m in pending):
                raise errors.not_ready("a message is being delivered or needs verification", "queue_delivering",
                                       hint=f"airship queue ls {u.id}")
        else:
            item = next((m for m in messages if m["id"] == a.message_id), None)
            if item is None:
                raise errors.not_found("queued message does not exist", "queue_message_not_found")
            if item["status"] != "pending":
                raise errors.not_ready(f'message is {item["status"]}; it cannot be changed', "queue_delivering",
                                       hint=f"airship queue ls {u.id}")
        if a.revision != snapshot["revision"]:
            raise errors.not_ready("queue changed; reload before editing", "queue_changed",
                                   hint=f"airship queue ls {u.id}", details={"revision": snapshot["revision"]})
        if a.action == "edit":
            if not a.text.strip():
                raise errors.usage("message is empty", "bad_args")
            policy.forbid_forgery(a.text)
            item["text"] = a.text
        elif a.action == "cancel":
            pending = [m for m in pending if m["id"] != a.message_id]
        elif a.action == "reorder":
            ids = a.message_ids
            if len(ids) != len(set(ids)) or set(ids) != {m["id"] for m in pending}:
                raise errors.usage("supply every pending message id exactly once", "invalid_value")
            by_id = {m["id"]: m for m in pending}
            pending = [by_id[id] for id in ids]
        if not ctx.dry_run:
            state.update(u.name, outbox=pending, queue_revision=snapshot["revision"] + 1)
        return {"unit": u.id, "revision": snapshot["revision"] + (not ctx.dry_run),
                "messages": pending + [m for m in messages if m["status"] == "delivered"]}
