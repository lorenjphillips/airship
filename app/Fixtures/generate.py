"""Regenerate neutral protocol fixtures: python3 app/Fixtures/generate.py."""
import json
import sys
from pathlib import Path

ROOT = Path(__file__).parent


def write(name, data, command=None):
    (ROOT / (name + ".json")).write_text(json.dumps({"schema": "airship/v1", "ok": True, "command": command or name.removesuffix("-dest").replace("-", " "), "data": data, "warnings": []}, indent=2) + "\n")


def generate():
    # Synthetic parent graph and programmatic detail reads; never run the sample command.
    programmatic = [
        {"name": "coordinator", "role": "orchestrator", "kind": "session", "runtime": "codex", "activity": "working"},
        {"name": "worker", "role": "agent", "kind": "session", "runtime": "codex", "parent": "coordinator", "activity": "working"},
        {"name": "command", "role": "lane", "kind": "command", "runtime": None, "parent": "worker", "activity": "working", "started": -135},
        {"name": "finished", "role": "lane", "kind": "runner", "runtime": "codex", "parent": "coordinator", "activity": "done", "result": {
            "status": "done", "summary": "Updated the retry checks", "commits": ["abc1234"],
            "links": [{"label": "PR #42", "url": "https://example.com/pull/42"}],
            "blocked": ["BLOCKED: waiting for review"], "assumed": ["ASSUMED(Use the existing retry limit.)"], "denied": ["deploy --production"]}},
        {"name": "orphan", "role": "agent", "kind": "session", "runtime": "codex", "parent": "host-b:missing", "activity": "idle"},
    ]
    for row in programmatic:
        row.update(id="host-a:" + row["name"], host="host-a", dir="/workspace/project", session_id="synthetic-" + row["name"])
    write("programmatic-tree", {"units": programmatic}, command="ls")
    for row in programmatic:
        write("show-" + row["name"], {"unit": row, "spec": {"argv": ["make", "check"]}, "exec": {},
              "result": row.get("result"), "exit": 0 if row["activity"] == "done" else None,
              "finished": None, "paths": {}, "history": [], "decisions": []}, command="show")
    write("peek-command", {"unit": "command", "host": "host-a", "target": "command", "activity": "working",
                           "lines": ["Checking sources…", "12 checks passed", "Checking documentation…"], "captured_at": -1}, command="peek")
    provider = {"id": "endpoint", "name": "Example endpoint", "base_url": "https://host.example/v1", "wire_api": "responses", "key_present": True, "models": []}
    provider_model = {"id": "example-model", "label": "Example model", "provider": "endpoint", "provider_name": "Example endpoint", "sources": ["provider", "fetched"]}
    write("providers-empty", {"providers": []}, command="providers ls")
    write("providers-configured", {"providers": [provider]}, command="providers ls")
    write("providers-models-loaded", {"providers": [{**provider, "models": [provider_model]}]}, command="providers ls")
    write("providers-ls", {"providers": [{**provider, "models": [provider_model]}]}, command="providers ls")
    (ROOT / "providers-test-failed.json").write_text(json.dumps({"schema": "airship/v1", "ok": False, "command": "providers test", "data": None,
        "error": {"kind": "refused", "code": "provider_request_failed", "message": "Provider connection failed", "hint": "Check the endpoint URL and key, then test again"}, "warnings": []}, indent=2) + "\n")
    write("close", {"history": {"id": "h-abcdef123456", "name": "planner", "resumable": True}}, command="close")
    for phase in ("signed_out", "waiting", "signed_in", "failed", "expired", "cancelled"):
        for runtime in ("claude", "codex"):
            active = phase == "waiting"
            data = {"runtime": runtime, "installed": True, "logged_in": phase == "signed_in",
                    "state": phase, "attempt": "synthetic-attempt" if active else None,
                    "expires_at": 1794000000 if active else None,
                    "url": ("https://auth.openai.com/codex/device" if runtime == "codex" else
                            "https://claude.ai/oauth/authorize?code=true&state=synthetic-state") if active else None,
                    "device_code": "ABCD-EFGH" if active and runtime == "codex" else None,
                    "manual_code": runtime == "claude", "input_required": active and runtime == "claude"}
            write("sign-in-" + runtime + "-" + phase, data, command="runtimes sign-in-status")
    write("runtimes-sign-in-status", {"runtime": "codex", "installed": True, "logged_in": False,
                                    "state": "signed_out", "attempt": None, "expires_at": None, "url": None, "device_code": None,
                                    "manual_code": False, "input_required": False}, command="runtimes sign-in-status")
    hosts = [
        {"id": "studio", "label": "Studio", "local": True, "permissions": {"mode": "ask", "label": "Asks first"}},
        {"id": "box-a", "label": "Box A", "ssh": "box-a", "permissions": {"mode": "auto", "label": "Auto-review"}},
        {"id": "box-b", "label": "Box B", "ssh": "box-b", "permissions": {"mode": "unattended", "label": "Full Access"}},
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
        if i == 1:
            frame["other"] = [
                {"id": "default:%0", "server": "default", "pane_id": "%0", "session": "scratch", "command": "zsh", "cwd": "/home/you/src/example", "activity": "shell", "activity_reason": "", "last_line": "example %", "adoptable": {"in_place": False, "reparent": False, "reason": "no supported runtime process"}},
                {"id": "default:%1", "server": "default", "pane_id": "%1", "session": "build", "command": "claude", "runtime": "claude", "activity": "working", "activity_reason": "Running the test suite", "last_line": "Checking the build", "adoptable": {"in_place": True, "reparent": True}},
                {"id": "default:%2", "server": "default", "pane_id": "%2", "session": "review", "command": "codex", "runtime": "codex", "activity": "needs_you", "activity_reason": "Permission needed", "last_line": "Allow the command?", "blocked": {"kind": "permission", "text": "Allow the agent to run the test command?", "options": ["Yes", "No"], "fingerprint": "synthetic-pane-dialog", "since": -85}, "adoptable": {"in_place": True, "reparent": True}},
            ]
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


def usage_fixtures():
    for state, percent, observed, reset in [("healthy", 28, -60, 3600), ("near-limit", 94, -60, 1800), ("exhausted", 100, -60, 900), ("unknown", None, None, None), ("reset-passed", 100, -3600, -60), ("stale", 75, -1800, 3600)]:
        window = {"id": "session", "used_percent": None if state == "reset-passed" else percent, "reported_used_percent": percent,
                  "window_minutes": 300, "resets_at": reset, "observed_at": observed,
                  "freshness": "stale" if state == "stale" else "fresh", "state": "reset_passed" if state == "reset-passed" else "fresh"}
        host = {"id": "studio", "accounts": [{"runtime": "codex", "account": "example-account", "plan": "Example plan" if percent is not None else None,
                  "windows": [window] if percent is not None else [], "observed_at": observed, "source": "local_rollout"},
                 {"runtime": "claude", "account": None, "plan": None,
                  "windows": [{**window, "id": "five_hour"}, {**window, "id": "seven_day", "window_minutes": 10080,
                               "used_percent": 42, "reported_used_percent": 42, "resets_at": 86400}] if percent is not None else [],
                  "observed_at": observed, "source": "local_statusline" if percent is not None else "local_transcript"}],
                "tokens": 123456 if percent is not None else None, "tokens_complete": percent is not None, "scope": "retained_sessions", "observed_at": -1,
                "units": [{"unit": "planner", "runtime": "codex", "session_id": "example-session", "tokens": 123456 if percent is not None else None}]}
        if percent is not None:
            host["accounts"][0]["windows"].append({**window, "id": "weekly", "window_minutes": 10080, "used_percent": 42, "reported_used_percent": 42, "resets_at": 86400})
        write("usage-" + state, {"hosts": [host]}, command="usage")
        if state == "healthy":
            write("usage", {"hosts": [host]}, command="usage")
            path = ROOT / "status.jsonl"
            frames = [json.loads(line) for line in path.read_text().splitlines()]
            frames[0]["event"]["data"]["usage"] = host
            path.write_text("".join(json.dumps(frame) + "\n" for frame in frames))


def transcripts():
    def event(i, kind, text=None, tool=None):
        item = {"id": f"event-{i}", "ts": -1800 + i, "kind": kind, "truncated": False}
        if text is not None:
            item["text"] = text
        if tool is not None:
            item["tool"] = tool
        return item

    def tool(i, category, title, text, diff=None, status="ok"):
        return event(i, "tool", tool={"call_id": f"call-{i}", "name": category.capitalize(), "category": category,
                                      "title": title, "input": {}, "status": status,
                                      "result": {"text": text, "diff": diff, "exit": 0 if status == "ok" else None}})

    diff = "--- a/src/retry.py\n+++ b/src/retry.py\n@@ -12,4 +12,6 @@\n def retry(request):\n-    return request()\n+    for attempt in range(3):\n+        if result := request():\n+            return result\n     return None"
    events = [event(0, "notice", "Conversation started")]
    for turn in range(12):
        base = turn * 10 + 1
        events.extend([
            event(base, "user", ["Review the retry flow. Keep the change small and explain the tradeoffs.",
                                 "What happens when the network comes back?", "Add a focused regression check."][turn % 3]),
            event(base + 1, "thinking", "I’ll inspect the request boundary and existing checks before changing the retry policy."),
            tool(base + 2, "read", "src/retry.py", "Read 84 lines"),
            tool(base + 3, "search", "Find request timeout handling", "3 matches in 2 files"),
            event(base + 4, "assistant", "### Keep retries at the boundary\nThe caller already handles **unavailable connections**. I’ll preserve that contract and cap retries at `3`.\n\n- Retry only transient failures.\n- Leave cancellation with the caller.\n- Keep the original error after the final attempt.\n\nSee the [request guide](https://example.com/guide) for the expected behavior."),
            tool(base + 5, "edit", "src/retry.py · bounded retries", "Updated the retry boundary.", diff),
            tool(base + 6, "shell", "python3 -m unittest test_retry", "Ran 8 tests in 0.04s\nOK"),
            event(base + 7, "assistant", "The retry path now stops after three attempts. Cancellation still exits immediately.\n\n```python\nresult = retry(request)\nassert result is not None\n```\n\nAll eight checks pass. The next step is to exercise a connection that recovers on the second attempt."),
        ])
    write("transcript", {"unit": "planner", "host": "studio", "runtime": "claude", "session_id": "synthetic-session", "events": events, "before": "synthetic-older", "cursor": "synthetic-tail"})
    write("transcript-working", {"unit": "planner", "host": "studio", "runtime": "claude", "session_id": "synthetic-session", "events": events[:-2] + [tool(117, "shell", "python3 -m unittest test_retry", None, status="running")], "before": "synthetic-older", "cursor": "synthetic-working"}, command="transcript")
    write("transcript-awaiting", {"unit": "planner", "host": "studio", "runtime": "claude", "session_id": None, "events": [], "reason": "transcript_missing", "before": None, "cursor": "synthetic-awaiting"}, command="transcript")
    write("transcript-empty", {"unit": "planner", "host": "studio", "runtime": "claude", "session_id": None, "events": [], "before": None, "cursor": "synthetic-empty"}, command="transcript")
    write("transcript-earlier", {"unit": "planner", "host": "studio", "runtime": "claude", "session_id": "synthetic-session", "events": [event(-2, "user", "Start with the existing request flow."), event(-1, "assistant", "I’ll read the request boundary first.")], "before": None, "cursor": "synthetic-older"}, command="transcript")
    write("transcript-full", {"unit": "planner", "host": "studio", "runtime": "claude", "session_id": "synthetic-session", "events": [tool(6, "edit", "src/retry.py · bounded retries", "Updated the retry boundary.", diff)], "before": None, "cursor": "synthetic-tail"}, command="transcript")
    def letters(index):
        value = ""
        while True:
            value = chr(97 + index % 26) + value
            index = index // 26 - 1
            if index < 0:
                return value
    large = [{"id": "message-" + letters(i), "ts": -1, "kind": "assistant" if i % 2 else "user", "text": "A bounded conversation with `inline code`.", "truncated": False} for i in range(5000)]
    write("transcript-5000", {"unit": "planner", "host": "studio", "runtime": "claude", "session_id": "synthetic-large", "events": large, "before": None, "cursor": "synthetic-5000"}, command="transcript")
    frames = [{"schema": "airship/v1", "event": {"type": "transcript", "unit": "planner", "host": "studio", "data": item}} for item in events[-8:]]
    frames.append({"schema": "airship/v1", "event": {"type": "transcript_reset", "unit": "planner", "host": "studio", "data": {"session_id": "synthetic-next"}}})
    (ROOT / "transcript.jsonl").write_text("".join(json.dumps(frame) + "\n" for frame in frames))
    write("dialog", {"unit": "review-api", "blocked": {"kind": "permission", "text": "Allow the agent to update the retry boundary?", "options": ["Yes, allow once (recommended)", "Yes, and don’t ask again for airship guide and airship status commands in this project", "Yes, and switch to auto mode · auto mode handles these prompts for you", "No, deny this request"], "fingerprint": "synthetic-dialog", "since": -85}})
    write("dialog-many", {"unit": "review-api", "blocked": {"kind": "question", "text": "Which validation should run next?", "options": ["Run the focused checks (recommended)", "Review the request boundary and its cancellation behavior before changing the implementation", "Inspect the retry budget", "Check error reporting", "Review connection recovery", "Verify timeout behavior", "Review the diff", "Check the public contract", "No, leave this for later"], "fingerprint": "synthetic-many", "since": -85}}, command="dialog")
    for kind, text in (("login", "Not logged in · Run /login"), ("trust", "Do you trust the files in this folder?"),
                       ("bypass_confirm", "Enable bypass permissions?"), ("picker", "Select a conversation")):
        write("dialog-" + kind, {"unit": "test-queue", "blocked": {"kind": kind, "text": text,
              "options": [], "fingerprint": "synthetic-" + kind, "since": -85},
              "screen_tail": "The previous task finished.\n✻ Finished in 2m 52s\n" + text + "\ntest-queue\n❯..."}, command="dialog")
    write("dialog-terminal", {"unit": "review-api", "blocked": {"kind": "trust", "text": "Confirm that you trust this project in the terminal", "options": ["Trust"], "fingerprint": "synthetic-trust", "since": -85}}, command="dialog")
    (ROOT / "transcript-error.json").write_text(json.dumps({"schema": "airship/v1", "ok": False, "error": {"code": "unreachable", "message": "Could not reach the host", "hint": "Check the host connection, then retry. Your draft is preserved."}}) + "\n")



def search_fixtures():
    rows = [{"host":host,"unit":unit,"session_id":"synthetic-session","event_id":"event-115","ts":-1800,
             "runtime":"claude","snippet":text,"ranges":[[text.lower().index("retry"),text.lower().index("retry")+5]]}
            for host,unit,text in [("studio","build-auth","Keep the retry boundary small. Cancellation stays with the caller."),
                                   ("studio","build-auth","The earlier retry decision: preserve the original error after three attempts."),
                                   ("box-a","planner","Run the retry regression check before changing the request flow.")]]
    # Distinct anchors for synthetic grouped results.
    for index,row in enumerate(rows): row["event_id"] = "event-" + str(115-index)
    write("search", {"results":rows,"before":"synthetic-next","cursor":"synthetic-page","complete":True,"warnings":[]}, command="search")
    write("search-empty", {"results":[],"before":None,"cursor":"synthetic-page","complete":True,"warnings":[]}, command="search")
    write("search-indexing", {"results":[],"before":"synthetic-continue","cursor":"synthetic-page","complete":False,"warnings":[]}, command="search")
    (ROOT / "search-error.json").write_text(json.dumps({"schema":"airship/v1","ok":False,"command":"search","error":{"kind":"unreachable","code":"unreachable","message":"Could not reach the history host","hint":"Check the host connection, then retry."}})+"\n")


if __name__ == "__main__":
    generate()
    usage_fixtures()
    transcripts()
    search_fixtures()
    sys.path.insert(0, str(ROOT.parents[1]))
    from airship.install.host_setup import setup_prompt
    write("host-setup-prompt", setup_prompt(), command="host setup-prompt")
    for runtime in ("claude", "codex"):
        write("host-setup-prompt-" + runtime, setup_prompt(runtime=runtime), command="host setup-prompt")
    write("host-check", {"hosts": {"box-b": {"verdict": "warn", "checks": [
        {"id": "ssh", "level": "pass", "title": "Secure connection", "detail": "box-b"},
        {"id": "python", "level": "pass", "title": "Python 3.12 or newer", "detail": "3.12.8"},
        {"id": "tmux", "level": "pass", "title": "tmux 3.2 or newer", "detail": "3.4"},
        {"id": "runtime.claude.login", "level": "pass", "title": "Claude Code", "detail": "Signed in"},
        {"id": "runtime.codex", "level": "warn", "title": "Codex is not installed", "remedy": "Optional: install Codex on this machine if you want to use it."}
    ]}}}, command="host check")
