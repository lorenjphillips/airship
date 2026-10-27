"""Regenerate neutral protocol fixtures: python3 app/Fixtures/generate.py."""
import json
from pathlib import Path

ROOT = Path(__file__).parent


def write(name, data, command=None):
    (ROOT / (name + ".json")).write_text(json.dumps({"schema": "airship/v1", "ok": True, "command": command or name.removesuffix("-dest").replace("-", " "), "data": data, "warnings": []}, indent=2) + "\n")


def generate():
    hosts = [
        {"id": "studio", "label": "Studio", "local": True, "permissions": {"mode": "ask", "label": "Asks first"}},
        {"id": "box-a", "label": "Box A", "ssh": "box-a", "permissions": {"mode": "auto", "label": "Auto-review"}},
        {"id": "box-b", "label": "Box B", "ssh": "box-b", "permissions": {"mode": "unattended", "label": "Unattended"}},
    ]
    frames = []
    activities = ["working", "idle", "needs_you", "asked", "starting", "refreshing", "moving", "done", "failed", "stopped", "unknown", "running", "shell"]
    names = ["planner", "build-auth", "review-api", "docs-agent", "test-queue", "schema-agent", "sync-worker", "build-ui", "lint-config", "cache-agent", "audit-agent", "package-job", "shell-job"]
    for i, h in enumerate(hosts):
        host = h["id"]
        units = []
        indices = range(0, 4) if i == 0 else range(4, 8) if i == 1 else range(8, 13)
        for n in indices:
            u = {"id": f"{host}:{names[n]}", "host": host, "name": names[n], "role": "orchestrator" if n in (0, 4) else "lane" if n in (1, 2, 5, 7, 8, 11, 12) else "agent", "runtime": "claude" if n % 2 == 0 else "codex", "activity": activities[n], "model": "example-model", "effort": "high", "ctx_tokens": 92000, "ctx_limit": 280000, "ctx_limit_source": "derived:70%", "caps": {"refresh": n % 2 == 0}, "reason": ["Checking the test suite", "Waiting for the next task", "Permission needed", "Question in last turn"][n % 4], "since": -120, "started": -3600, "permissions": {"mode": h["permissions"]["mode"], "matches_host": True}, "framework": {"chips": [{"text": "checks pass", "tone": "ok"}]}, "dir": "/home/you/src/example"}
            # Lanes the host's orchestrator started nest under it in the sidebar.
            u["parent"] = {1: "planner", 2: "planner", 5: "test-queue", 7: "test-queue"}.get(n)
            if n == 2:
                u["blocked"] = {"kind": "permission", "text": "Allow the agent to write build output?", "options": ["Yes", "No"], "fingerprint": "synthetic-dialog", "since": -85}
            if n == 6:
                u["move"] = {"id": "mv-example", "role": "source", "phase": "transfer", "state": "active", "peer": "box-b"}
            units.append(u)
        decisions = []
        if i == 0:
            decisions = [{"id": "d-abcdef123456", "host": host, "asker": {"kind": "unit", "unit": "planner"}, "created": -180, "status": "open", "question": "Enable the new retry path behind a flag?", "recommendation": "Yes, default off", "options": ["Yes, default off", "Ship it on"], "context": "The test suite passes. A flag lets us measure before rollout."}]
        if i == 1:
            decisions = [{"id": "d-fedcba654321", "host": host, "asker": {"kind": "external", "label": "nightly-check"}, "created": -80, "status": "moving", "moving_to": "box-b", "question": "Keep the larger cache?", "recommendation": "Keep it", "options": ["Keep it", "Remove it"]}]
        frame = {**h, "reachable": True, "ts": -1, "version": "1.0.0", "metrics": {"cpus": 8, "mem_gb": 16, "mem_free_pct": 65 - i * 14}, "capacity": {"used": len(units), "slots": 8, "heavy_used": 1, "heavy_slots": 2}, "units": units, "decisions": decisions, "other": [{"id": "default:%7", "server": "default", "pane_id": "%7", "session": "scratch", "name": "agent", "activity": "idle", "runtime": "claude", "last_line": "Ready", "adoptable": {"in_place": True, "reparent": True}}], "history": [{"id": "h-abcdef123456", "name": "completed-task", "resumable": True, "closed": -2000}], "events": [], "moves": [], "framework": {"identity": "example@1.0.0", "warnings": []}, "tmux": {"server": {"hosted_by": "app", "rehost_pending": False}}}
        if i == 2:
            frame["moves"] = [{"id": "mv-frozen", "unit": "build-retry", "from": "box-a", "to": "box-b", "phase": "verify", "failed_phase": "verify", "state": "frozen", "error": "Destination unreachable"}, {"id": "mv-rollback", "unit": "test-agent", "from": "studio", "to": "box-b", "state": "rolled_back", "failed_phase": "start", "error": "Runtime not logged in"}, {"id": "mv-cleanup", "unit": "docs-agent", "from": "box-a", "to": "box-b", "state": "release_pending"}]
        frames.append({"schema": "airship/v1", "command": "status", "host": "studio", "event": {"type": "host", "host": host, "ts": -1, "data": frame}})
    (ROOT / "status.jsonl").write_text("".join(json.dumps(frame) + "\n" for frame in frames))
    write("host-ls", {"hosts": hosts})
    write("version", {"version": "1.0.0", "schema": "airship/v1"})
    # One failing and one warning check so the Doctor sheet renders fail/warn rows and "Copy fix"; ids stay clear of
    # tmux.*, runtime.* and init.* (which drive the Setup screen) and of claude/codex (runtime detection).
    write("doctor", {"verdict": "fail", "checks": [
        {"id": "tmux.version", "level": "pass", "title": "tmux ready"},
        {"id": "host.python", "level": "pass", "title": "Python 3.12 found"},
        {"id": "hooks.notify", "level": "fail", "title": "Notification hook not installed", "detail": "Agents cannot raise decisions until the hook is in place.", "remedy": "Reinstall the hooks.", "command": ["airship", "hooks", "install"]},
        {"id": "disk.free", "level": "warn", "title": "Less than 5 GB free", "detail": "Worktrees and session logs need room.", "remedy": "Free space or move worktrees to another volume."},
    ]})
    # A framework with one lane role, so the New lane form previews the role / ref / tier path.
    write("framework-describe", {"identity": "example@1.0.0", "source": "~/.airship/frameworks/example",
                                 "roles": [{"name": "review", "kind": "lane", "summary": "Reviews a change by reference", "ref": {"type": "issue", "pattern": "^[A-Z]+-[0-9]+$", "help": "ENG-123"}, "default_tier": "standard", "flags": [{"name": "strict", "type": "bool", "help": "Fail on warnings"}]}],
                                 "tiers": [{"name": "standard", "use": "Everyday changes"}, {"name": "deep", "use": "Large or risky changes"}],
                                 "settings": [{"key": "review.max_files", "type": "number", "default": 40, "description": "Largest change a lane will review"}]})
    write("framework-ls", {"active": "example", "frameworks": [{"name": "example", "active": True, "version": "1.0.0"}, {"name": "none", "active": False}]})
    write("models-ls", {"hosts": [{"id": h["id"], "runtimes": {rt: {"installed": True, "models": [{"id": "example-model", "label": "Example model", "window": 400000, "window_source": "roster", "efforts": ["low", "medium", "high"]}]} for rt in ["claude", "codex"]}} for h in hosts]})
    write("models-defaults", {"role_runtimes": {"agent": "claude", "lane": "codex", "orchestrator": "claude"}, "runtimes": {rt: {role: {"model": "example-model", "effort": "high", "ctx_window": 400000, "ctx_limit": 280000} for role in ["agent", "lane", "orchestrator", "default"]} for rt in ["claude", "codex"]}})
    write("host-show", {"host": {"id": "studio"}, "permissions": {"mode": "ask", "flags": {"claude": {"ask": ["--permission-mode", "default"], "auto": ["--permission-mode", "auto"], "unattended": ["--dangerously-skip-permissions"]}, "codex": {"ask": ["--ask-for-approval", "on-request"], "unattended": ["--dangerously-bypass-approvals-and-sandbox"]}}}})
    write("host-set", {"affected_units": ["planner", "build-auth"], "from": "ask", "to": "unattended"})
    for frame in frames:
        data = frame["event"]["data"]
        mode = data["permissions"]["mode"]
        write("host-set-" + data["id"], {"affected_units": [u["name"] for u in data["units"]], "from": mode, "to": mode}, command="host set")

    checks = [{"id": "dest.permissions", "level": "warn", "title": "Destination reviews tools", "detail": "The destination reviewer may approve routine commands.", "remedy": "Review destination permissions."}, {"id": "repo.workspace", "level": "pass", "title": "Workspace ready"}]
    write("move-check", {"unit": "studio:build-auth", "from": "studio", "hosts": {"box-a": {"verdict": "warn", "headline": "Permission mode changes", "checks": checks}, "box-b": {"verdict": "ok", "checks": [checks[1]]}}})
    write("move-check-dest", {"unit": "studio:build-auth", "from": "studio", "to": "box-a", "verdict": "warn", "checks": checks, "plan": {"session": {"strategy": "resume"}, "workspace": {"lands_at": "~/.airship/worktrees/example/build-auth", "repo": "example repository", "carry": {"commits": 2, "staged": 1, "unstaged": 3, "untracked": 1, "ignored": 1, "ignored_examples": [".env.local"], "mb": 1.8}, "not_carried": [{"path": "node_modules", "why": "rebuilt"}]}, "permissions": {"source": "ask", "dest": "auto"}, "deps": ["package install"], "estimated_seconds": 35}})
    write("evacuate", {"plan": [{"unit": "build-auth", "to": "box-a"}]})
    write("move-show", {"id": "mv-example", "events": [{"ts": -120, "phase": "preflight", "msg": "Checks passed"}, {"ts": -90, "phase": "transfer", "msg": "Copying 1.8 MB"}], "phases": [{"name": "quiesce", "ms": 400}, {"name": "freeze", "ms": 120}, {"name": "snapshot", "ms": 900}, {"name": "transfer", "ms": 3400}], "recovery": [{"label": "resume", "command": "airship move resume mv-example"}]})
    # The frozen move: failed at verify, so the stepper shows the failed ring and the recovery differs.
    write("move-show-mv-frozen", {"id": "mv-frozen", "events": [{"ts": -600, "phase": "preflight", "msg": "Checks passed"}, {"ts": -540, "phase": "transfer", "msg": "Copied 2.1 MB"}, {"ts": -500, "phase": "start", "msg": "Session resumed on box-b"}, {"ts": -480, "phase": "verify", "status": "failed", "msg": "Destination unreachable: box-b did not answer within 10 s"}],
                                   "phases": [{"name": "quiesce", "ms": 2100}, {"name": "freeze", "ms": 140}, {"name": "snapshot", "ms": 1200}, {"name": "transfer", "ms": 4800}, {"name": "prepare", "ms": 700}, {"name": "start", "ms": 2600}],
                                   "recovery": [{"label": "resume", "command": "airship move resume mv-frozen"}, {"label": "roll back", "command": "airship move rollback mv-frozen --dest-down=box-b --operator"}]})


if __name__ == "__main__":
    generate()
