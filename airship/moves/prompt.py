"""Move continuation messages and boundary-aware path mapping."""
from __future__ import annotations

import os
import re

from .. import util



def map_path(path: str, path_map: dict[str, str]) -> str:
    pairs = sorted(((s.rstrip("/"), d.rstrip("/")) for s, d in path_map.items() if s),
                   key=lambda pair: -len(pair[0]))
    if not pairs:
        return path
    # One substitution prevents rewriting a destination that overlaps a source prefix.
    pattern = "|".join(re.escape(src) + r"(?=$|/|[\s'\"])" for src, _ in pairs)
    return re.sub(r"(?<![\w/.-])(?:" + pattern + ")", lambda m: dict(pairs)[m.group()], path)


def _mapped(value, path_map):
    if isinstance(value, str):
        return map_path(value, path_map)
    if isinstance(value, list):
        return [_mapped(v, path_map) for v in value]
    if isinstance(value, dict):
        return {k: _mapped(v, path_map) for k, v in value.items()}
    return value


def resume_prompt(rec: dict, manifest: dict, report: dict) -> str:
    unit = rec.get("spec") or manifest.get("unit") or rec.get("unit") or {}
    if isinstance(unit, str):
        unit = {"name": unit}
    ws = manifest.get("workspace", manifest)
    source = rec.get("from") or rec.get("src") or rec.get("source") or "the source"
    parts = [f"You were moved from {source} to {rec.get('to', rec.get('dst', 'the destination'))} by airship."]
    if ws.get("mode", "").startswith("git"):
        if ws.get("mode") == "git-shared":
            parts.append("You now have a worktree of your own at the same commit, with the files changed since you started carried over.")
        else:
            branch = ws.get("branch")
            parts.append("Your work is intact: " + ("branch " + branch if branch else "detached HEAD") +
                         " at " + ws.get("head", "")[:12] + ", with your staged, unstaged and untracked changes carried over.")
    if rec.get("when", rec.get("opts", {}).get("when")) == "now":
        parts.append("Your last turn was interrupted mid-step: re-run the command you were in the middle of.")
    elif report.get("stops") or report.get("plan", {}).get("stops"):
        parts.append("These processes were stopped: " + ", ".join(report.get("stops") or report["plan"]["stops"]) + ". Start them again if you need them.")
    else:
        parts.append("Any process you had running (servers, tests) was stopped; start it again if you need it.")
    last = rec.get("last_step") or unit.get("last_step")
    parts.append('Continue from your last completed step: "' + util.one_line(last, 240) + '"' if last else
                 "Continue from your last completed step.")
    mapping = rec.get("path_map") or report.get("plan", {}).get("workspace", {}).get("path_map") or {}
    changed = [f"{src} is now {dst}" for src, dst in mapping.items() if os.path.normpath(src) != os.path.normpath(dst)]
    if changed:
        parts.append("Paths changed: " + ", and ".join(changed) + ". Use the new paths; old ones in your history no longer exist.")
    landed = rec.get("branch") or rec.get("dest_branch")
    if landed and ws.get("branch") and landed != ws["branch"]:
        remote = (ws.get("identity") or {}).get("upstream_remote") or "origin"
        parts.append(f"Branch renamed to {landed}; push with `git push {remote} {landed}:{ws['branch']}`.")
    for job in rec.get("rehydrate", []):
        if not job.get("ok"):
            parts.append(f"`{job.get('cmd', job.get('id'))}` failed here ({job.get('last_line', 'unknown error')}); run it before tests.")
    left = ws.get("left_behind") or manifest.get("left_behind") or []
    if left:
        parts.append("Left behind: " + ", ".join(p.get("path", p.get("id", "item")) if isinstance(p, dict) else p for p in left) + ".")
    for c in report.get("containers", []):
        parts.append(f"Compose services {c.get('project', c.get('name', ''))} are still running on the source.")
    model = report.get("plan", {}).get("model", {})
    if model.get("changed"):
        parts.append(f"The model here is {model.get('value')}.")
    caps = unit.get("caps") or {}
    if unit.get("role") == "orchestrator":
        parts.append("Your lanes did not move; your open decisions moved with you.")
    elif caps.get("inbox"):
        parts.append("Your open decisions moved with you.")
    for note in [*rec.get("notes", []), report.get("resume_note"), rec.get("note")]:
        if note:
            parts.append(str(note))
    return " ".join(parts)


def rollback_prompt(rec: dict) -> str:
    error = rec.get("error") or "unknown reason"
    reason = error.get("message", str(error)) if isinstance(error, dict) else error
    source = rec.get("from") or rec.get("src") or rec.get("source") or rec.get("host") or "the source"
    text = f"A move to {rec.get('to', rec.get('dst', 'the destination'))} failed at {rec.get('failed_phase', 'prepare')} ({reason}); you're still on {source} with your work untouched."
    return text + (" " + rec["hint"] if rec.get("hint") else "")
