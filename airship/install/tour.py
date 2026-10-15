"""A disposable walkthrough of launch, decisions and verbatim delivery."""
from __future__ import annotations

import secrets
import time
from typing import TYPE_CHECKING

from .. import errors, paths, store
from ..context import Ctx
from ..model import Caller, ROLE_PRESETS, UnitSpec

if TYPE_CHECKING:
    import argparse



def tour(ctx, runtime: str = "stub", keep: bool = False) -> dict:
    from ..core import decisions, delivery, units
    if runtime not in ("stub", "claude", "codex"):
        raise errors.usage("unsupported tour runtime", "invalid_value")
    from ..core import placement
    prefix = "tour-" + secrets.token_hex(4)
    names = [prefix + "-orch", prefix + "-lane"]
    cap = placement.capacity(ctx, ctx.host_id)
    free = cap.slots - cap.used - cap.reserved
    if free < 2:
        raise errors.no_capacity(f"the tour needs two free slots ({free} free of {cap.slots})",
                                 hint=f"stop a unit or raise host slots: airship host set {ctx.host_id} --slots {cap.slots + 2 - free}")
    if ctx.dry_run:
        return {"steps": [{"name": "plan", "ok": True, "ms": 0, "detail": ", ".join(names)}], "kept": []}
    created, steps, decision_id, failure = [], [], None, None
    current = "start orchestrator"
    began = time.monotonic()
    def step(name, detail, ok=True):
        nonlocal began
        row = {"name": name, "ok": ok, "ms": int((time.monotonic() - began) * 1000), "detail": detail}
        steps.append(row)
        ctx.emit({"type": "check", "data": row, "msg": name + ": " + detail})
        began = time.monotonic()
    try:
        for role, name in zip(("orchestrator", "lane"), names):
            current = "start " + role
            spec = UnitSpec(name=name, role=role, runtime=runtime, cwd=str(paths.home()),
                            settings={"tour": runtime == "stub"}, parent=names[0] if role == "lane" else None)
            prompt = None if runtime == "stub" else "Wait for the tour decision." if role == "orchestrator" else "Wait for the tour to finish."
            unit = units.start(ctx, spec, prompt=prompt)
            created.append(unit.name)
            step(current, unit.id)
        current = "wait for input"
        units.wait_until(ctx, names[0], "ready", 15)
        current = "ask decision"
        asker = Ctx(cfg=ctx.cfg, host_id=ctx.host_id)
        asker.set("caller", Caller(kind="unit", unit=names[0], host=ctx.host_id, role="orchestrator", caps=ROLE_PRESETS["orchestrator"]))
        decision = decisions.ask(asker, "Continue this tour?", "Continue.", ["Continue.", "Stop."], "Disposable tour decision.", None)
        decision_id = decision.id
        step(current, decision.id)
        current = "answer decision"
        result = decisions.answer(ctx, decision.id, text="Continue.  Keep these two spaces.", operator=True)
        answered = decisions.get(decision.id)
        deadline = time.monotonic() + 10
        while not answered.delivered and time.monotonic() < deadline:
            delivery.deliver_answers(names[0], [answered])
            time.sleep(0.1)
            answered = decisions.get(decision.id)
        step(current, answered.answer or "", answered.answer == "Continue.  Keep these two spaces.")
        current = "verify delivery"
        expected = decisions.answer_message(answered)
        view = units.peek(ctx, names[0], lines=200)
        screen = str(view.get("screen", view.get("text", "")))
        if runtime == "stub":
            deadline = time.monotonic() + 5
            received = []
            def has_receipt(rows):
                return any(row.get("text") == expected or
                           (row.get("via") == "hook_session_start" and expected in row.get("text", ""))
                           for row in rows)
            while time.monotonic() < deadline:
                received = store.read_jsonl(paths.unit_dir(names[0]) / "stub-received.jsonl")
                if has_receipt(received):
                    break
                time.sleep(0.1)
            exact = has_receipt(received)
        else:
            exact = expected in screen or bool(answered.delivered_via)
        step(current, expected, bool(answered.delivered) and exact)
    except errors.AirshipError as exc:
        failure = exc.to_json()
        step(current, exc.message, False)
    finally:
        # --keep keeps a tour that got both units up; a failed half-started tour is always removed.
        if not keep or failure or len(created) < len(names):
            for name in reversed(created):
                try:
                    units.stop(ctx, name)
                    units.close(ctx, name)
                except errors.AirshipError as exc:
                    step("cleanup " + name, exc.message, False)
            if decision_id:
                paths.decision_file(decision_id).unlink(missing_ok=True)
            for p in paths.history_dir().glob("*.json"):
                if store.read_json(p, {}).get("name") in names:
                    p.unlink()
    kept = keep and not failure and len(created) == len(names)
    result = {"steps": steps, "kept": [f"{ctx.host_id}:{name}" for name in created] if kept else []}
    if failure:
        result["error"] = failure
    return result


def cmd_tour(ctx: Ctx, a: argparse.Namespace) -> dict:
    result = tour(ctx, a.runtime, a.keep)
    if any(not step["ok"] for step in result["steps"]):
        if result.get("error"):
            raise errors.AirshipError.from_json(result.pop("error"), data=result)
        raise errors.AirshipError("internal", "tour verification or cleanup failed", data=result)
    return result
