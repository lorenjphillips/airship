"""Shared, standalone helpers for the default framework executables."""
from __future__ import annotations
import datetime
import importlib.util
import json
import os
import re
import shlex
import subprocess
import sys
from pathlib import Path

# Extracted frameworks use the installed zipapp; source-tree tests use the package root.
for _root in (Path(os.environ.get("AIRSHIP_HOME", "")) / "lib/airship.pyz", *Path(__file__).resolve().parents):
    if _root.is_file() and _root.suffix == ".pyz" or (_root / "airship/__init__.py").is_file():
        sys.path.insert(0, str(_root))
        break
from airship import store


def _module(name):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(name + ".py"))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def _run(argv, cwd=None, check=True, input=None):
    p = subprocess.run(argv, cwd=cwd, input=input, text=True, capture_output=True,
                       stdin=subprocess.DEVNULL if input is None else None, timeout=900)
    if check and p.returncode:
        raise RuntimeError(f"{shlex.join(argv)}: {p.stderr.strip() or p.stdout.strip()}")
    return p


def _git(spec, *args, check=True):
    return _run(["git", *args], spec.get("cwd"), check).stdout.strip()


def _forge(op, spec, **values):
    return _module("forge")._call(op, {"cwd": spec.get("cwd"), "repo": spec.get("repo", {}), **values})


def _time(value):
    if isinstance(value, (int, float)):
        return value
    try:
        return int(datetime.datetime.fromisoformat(value.replace("Z", "+00:00")).timestamp())
    except (ValueError, AttributeError, TypeError):
        return 0


def _reply(request, result, state=None):
    response = {"api": 1, "ok": True, "result": result}
    if state is not None:
        response["state"] = state
    sys.stdout.write(json.dumps(response) + "\n")


def _entry(hooks, fn, dry=None):
    try:
        request = json.load(sys.stdin)
        if request.get("hook") == "describe":
            _reply(request, {"hooks": hooks, "version": "1.0.0"})
        elif request.get("dry_run"):
            # A dry run never touches the forge: `dry` supplies the placeholders a plan needs.
            _reply(request, dry(request) if dry else {})
        elif request.get("hook") not in hooks:
            raise ValueError("unsupported hook")
        else:
            result = fn(request)
            if isinstance(result, tuple):
                _reply(request, *result)
            else:
                _reply(request, result)
    except Exception as exc:
        sys.stdout.write(json.dumps({"api": 1, "ok": False, "error": {"code": "framework_failed", "message": str(exc)}}) + "\n")
        raise SystemExit(1)


def _runner(role):
    if len(sys.argv) > 1 and sys.argv[1] == "describe":
        _entry([], lambda _: {})
        return
    unit_dir = Path(os.environ["AIRSHIP_UNIT_DIR"])
    spec = store.read_json(os.environ["AIRSHIP_SPEC"], {})
    metadata = spec.get("worktree") or {}
    for key in ("ref", "flags", "vars", "repo", "branch", "base", "mode"):
        spec.setdefault(key, metadata.get(key))
    spec.setdefault("unit", spec.get("name"))
    spec["repo"] = spec.get("repo") or {}
    spec["mode"] = os.environ.get("AIRSHIP_MODE") or spec.get("mode") or spec.get("permission") or "ask"
    checkpoint = unit_dir / "runner.json"
    state = store.read_json(checkpoint, {}) or {}
    state.setdefault("steps", {})
    def step(name, fn):
        if name not in state["steps"]:
            value = fn()
            state["steps"][name] = value
            with store.locked(store.lock_path(checkpoint)):
                store.write_json(checkpoint, state)
        return state["steps"][name]
    try:
        if not spec.get("base") or spec["base"] == "@default":
            default = spec["repo"].get("default_branch") or _git(spec, "symbolic-ref", "refs/remotes/origin/HEAD", check=False) or "HEAD"
            if not default.startswith("refs/") and default != "HEAD":
                default = "refs/remotes/origin/" + default
            spec["base"] = _git(spec, "rev-parse", default)
        spec["base"] = _git(spec, "rev-parse", spec["base"])
        result = _gate(spec, unit_dir, step) if role == "gate" else _agent_runner(role, spec, unit_dir, step)
    except Exception as exc:
        result = {"status": "failed", "summary": str(exc), "chips": [{"text": "failed", "tone": "bad"}]}
    with store.locked(store.lock_path(unit_dir / "result.json")):
        store.write_json(unit_dir / "result.json", result)
    sys.stdout.write(result.get("summary", "") + "\n")
    raise SystemExit({"done": 0, "blocked": 2, "failed": 1}[result["status"]])


def _agent(spec, unit_dir, access):
    last = unit_dir / "last-message.md"
    argv = [os.environ["AIRSHIP_BIN"], "exec", "--key", "agent", "--access", access,
            "--prompt-file", spec["prompt_file"], "--last-message", str(last), "--json"]
    p = _run(argv, spec.get("cwd"), check=False)
    try:
        env = json.loads(p.stdout)
    except ValueError:
        raise RuntimeError("airship exec did not return JSON") from None
    if p.returncode or not env.get("ok"):
        raise RuntimeError(env.get("error", {}).get("message") or "agent failed")
    recorded = store.read_json(unit_dir / "exec.json", {}).get("agent", {})
    text = last.read_text() if last.exists() else recorded.get("last_message", "") or env.get("data", {}).get("last_message", "")
    return {"text": text, "denied": recorded.get("denied", env.get("data", {}).get("denied", []))}


def _notes(text, diff, denied):
    blocked = [{"question": q.strip(), "recommend": a.strip()} for q, a in
               re.findall(r"^BLOCKED:\s*(.*?)\s*(?:—|--)\s*recommend:\s*(.*)$", text, re.M)]
    assumed = re.findall(r"ASSUMED\(([^\n]*)\)", "\n".join(x for x in diff.splitlines() if x.startswith("+") and not x.startswith("+++")))
    notes = [f"- ASSUMED({x})" for x in assumed]
    notes += [f"- BLOCKED: {x['question']} — recommend: {x['recommend']}" for x in blocked]
    for denial in denied:
        label = denial if isinstance(denial, str) else json.dumps(denial)
        notes.append(f"- Not run here: {label}. Allow with airship framework settings tests.allow or change the host permission mode.")
    return blocked, assumed, "\n".join(notes)


def _footer(spec):
    return f"airship lane {spec.get('unit', '')} · tier {spec.get('tier') or '-'} · {spec.get('mode', 'ask')}"


def _agent_runner(role, spec, unit_dir, step):
    ref = str(spec.get("ref") or spec.get("tags", {}).get("ref") or "")
    def fetch():
        if role == "build":
            metadata = _forge("issue-get", spec, ref=ref) if ref.isdigit() else {"title": ref, "body": ref}
        else:
            metadata = _forge("pr-get", spec, ref=ref, with_reviews=role == "resolve", with_checks=role == "resolve")
        store.write_json(unit_dir / ("issue.json" if role == "build" else "pr.json"), metadata)
        if role == "review":
            metadata["diff_stat"] = _git(spec, "diff", spec.get("base", "HEAD~1") + "...HEAD", "--stat")
        # Append metadata to the already-rendered task prompt once (fetch is checkpointed).
        prompt_file = Path(spec["prompt_file"])
        with store.locked(store.lock_path(prompt_file)):
            store.write_text(prompt_file, prompt_file.read_text() + "\n\nTask context:\n" + json.dumps(metadata, indent=2)[:20000] + "\n")
        return metadata
    metadata = step("fetch", fetch)
    agent = step("agent", lambda: _agent(spec, unit_dir, "read" if role == "review" else "write"))
    text, denied = agent["text"], agent["denied"]
    blocked, assumed, notes = _notes(text, _git(spec, "diff", spec.get("base", "HEAD~1") + "...HEAD") if role != "review" else "", denied)
    if role == "review":
        body = text + "\n\n" + _footer(spec)
        step("post", lambda: _forge("pr-review" if spec.get("settings", {}).get("review.post_as") == "review" else "pr-comment", spec, ref=ref, body=body))
        counts = {k: len(re.findall(r"\[" + k + r"\]", text)) for k in ("BLOCKER", "MAJOR", "MINOR", "NIT")}
        summary = " · ".join(f"{v} {k}" for k, v in counts.items() if v) or "No findings"
        return {"status": "done", "summary": summary, "chips": [{"text": summary, "tone": "warn" if counts["BLOCKER"] or counts["MAJOR"] else "ok"}], "denied": denied, "data": {"counts": counts, "verdict": "changes-needed" if "VERDICT: changes-needed" in text else "ready"}}
    title = metadata.get("title", ref)
    def finalize():
        if _git(spec, "status", "--porcelain"):
            _git(spec, "add", "-A")
            _git(spec, "commit", "-m", title + (f" (#{ref})" if ref.isdigit() and role == "build" else ""))
        ahead = _git(spec, "rev-list", "--count", spec.get("base", "HEAD~1") + "..HEAD")
        return int(ahead or "0")
    ahead = step("finalize", finalize)
    if not ahead:
        return {"status": "blocked" if blocked else "failed", "summary": "no changes", "blocked": blocked, "denied": denied}
    # Includes assumptions introduced by finalizing previously uncommitted changes.
    blocked, assumed, notes = _notes(text, _git(spec, "diff", spec.get("base", "HEAD~1") + "...HEAD"), denied)
    branch = spec.get("branch") or _git(spec, "branch", "--show-current")
    default = spec.get("repo", {}).get("default_branch", "main")
    if not branch or branch.removeprefix("refs/heads/") == default:
        raise RuntimeError("refusing to push the default branch or detached HEAD")
    def push():
        p = _run(["git", "push", "-u", "origin", "HEAD:refs/heads/" + branch], spec.get("cwd"), check=False)
        if p.returncode and role == "resolve" and ("non-fast-forward" in p.stderr or "fetch first" in p.stderr):
            _git(spec, "pull", "--rebase", "origin", branch)
            _git(spec, "push", "origin", "HEAD:refs/heads/" + branch)
        elif p.returncode:
            raise RuntimeError(p.stderr)
        return {"branch": branch}
    step("push", push)
    if role == "build":
        def pr():
            existing = _forge("pr-list", spec, head=branch)
            if existing:
                return existing[0]
            summary = text.split("SUMMARY:", 1)[-1].strip()
            body = summary + (f"\n\nCloses #{ref}" if ref.isdigit() else "") + "\n\n## Notes\n" + (notes or "None.") + "\n\n" + _footer(spec)
            return _forge("pr-create", spec, title=title + (f" (#{ref})" if ref.isdigit() else ""), body=body,
                          head=branch, base=default, draft=bool(spec.get("flags", {}).get("draft") or blocked),
                          labels=[spec.get("settings", {}).get("labels.owner_prefix", "airship:") + spec["parent"]] if spec.get("parent") else [])
        pr_record = step("pr", pr)
    else:
        step("comment", lambda: _forge("pr-comment", spec, ref=ref, body=text.split("RESOLUTION:", 1)[-1] + "\n\n" + _footer(spec)))
        pr_record = metadata
    number = pr_record.get("number", ref)
    chips = [{"text": f"PR #{number}", "tone": "info", "url": pr_record.get("url", "")}]
    if blocked:
        chips.append({"text": "blocked", "tone": "warn"})
    if denied:
        chips.append({"text": f"{len(denied)} denied", "tone": "warn"})
    warnings = pr_record.get("warnings", [])
    if warnings:
        chips.append({"text": "owner label missing", "tone": "warn", "hint": "\n".join(warnings)})
    return {"status": "blocked" if blocked else "done", "summary": f"PR #{number}", "chips": chips,
            "links": [{"label": f"PR #{number}", "url": pr_record.get("url", "")}], "blocked": blocked,
            "assumed": assumed, "denied": denied, "data": {"pr": number, "branch": branch, "warnings": warnings}}


def _gate_command(spec):
    command = spec.get("settings", {}).get("gate.command")
    if command:
        return ["sh", "-c", command]
    root = Path(spec["cwd"])
    # Repository executables are available only through a trusted, pinned base blob.
    base = spec.get("base", "HEAD")
    blob = _run(["git", "show", base + ":.airship/gate"], spec["cwd"], check=False)
    if blob.returncode == 0:
        trusted = _run([os.environ["AIRSHIP_BIN"], "repo", "ls", "--json"], check=False)
        try:
            data = json.loads(trusted.stdout).get("data", {})
            rows = data.get("repos", data.get("trusted", []))
            identity = spec.get("repo", {})
            def matches(row):
                candidate = row.get("identity") or {}
                remotes = set((candidate.get("remotes") or {}).values()) & set((identity.get("remotes") or {}).values())
                roots = set(candidate.get("roots") or []) & set(identity.get("roots") or [])
                return bool(remotes or roots or str(root.resolve()) == row.get("path"))
            allowed = any(row.get("trusted") is True and matches(row) for row in rows if isinstance(row, dict))
        except (ValueError, TypeError):
            allowed = False
        if allowed:
            pinned = Path(os.environ["AIRSHIP_UNIT_DIR"]) / "gate.sh"
            store.write_text(pinned, blob.stdout, mode=0o700)
            return [str(pinned)]
        sys.stderr.write(".airship/gate present but repository is not trusted; run airship repo trust <dir> --operator\n")
    make = root / "Makefile"
    if make.exists():
        text = make.read_text()
        for target in ("check", "test"):
            if re.search(r"^" + target + r"\s*:", text, re.M):
                return ["make", target]
    package = root / "package.json"
    if package.exists() and "test" in store.read_json(package, {}).get("scripts", {}):
        manager = "pnpm" if (root / "pnpm-lock.yaml").exists() else "yarn" if (root / "yarn.lock").exists() else "bun" if any((root / f).exists() for f in ("bun.lock", "bun.lockb")) else "npm"
        return [manager, "test"]
    if any((root / f).exists() for f in ("pytest.ini", "conftest.py")) or any((root / f).exists() and marker in (root / f).read_text() for f, marker in (("pyproject.toml", "[tool.pytest"), ("setup.cfg", "[tool:pytest]"), ("tox.ini", "[pytest]"))):
        return ["pytest"]
    if (root / "go.mod").exists():
        return ["go", "test", "./..."]
    if (root / "Cargo.toml").exists():
        return ["cargo", "test"]
    raise RuntimeError('no gate command found; airship framework settings gate.command "<cmd>"')


def _gate(spec, unit_dir, step):
    prs = spec.get("flags", {}).get("prs", []) or []
    if isinstance(prs, str):
        prs = prs.split(",")
    base = spec.get("base") or _git(spec, "rev-parse", "HEAD")
    def setup():
        if prs:
            _git(spec, "checkout", "-B", "airship/" + spec.get("unit", "gate"), base)
            for pr in prs:
                refspec = _forge("pr-fetch-refspec", spec, ref=str(pr))["refspec"]
                _git(spec, "fetch", "origin", refspec)
                try:
                    _git(spec, "merge", "--no-ff", "--no-edit", "FETCH_HEAD")
                except RuntimeError:
                    _git(spec, "merge", "--abort", check=False)
                    raise RuntimeError(f"merge conflict at PR #{pr}") from None
        return {"head": _git(spec, "rev-parse", "HEAD")}
    head = step("setup", setup)["head"]
    step("deps", lambda: {"output": _run([os.environ["AIRSHIP_BIN"], "_rehydrate", spec["cwd"], "--json"], spec["cwd"]).stdout})
    command = _gate_command(spec)
    def run():
        p = _run(command, spec["cwd"], check=False)
        return {"exit": p.returncode, "tail": (p.stdout + p.stderr).splitlines()[-40:]}
    result = step("run", run)
    first_bad = None
    if result["exit"] and len(prs) > 1:
        def bisect():
            good, bad = 0, len(prs)
            while bad - good > 1:
                mid = (good + bad) // 2
                _git(spec, "checkout", "--detach", base)
                for pr in prs[:mid]:
                    _git(spec, "fetch", "origin", _forge("pr-fetch-refspec", spec, ref=str(pr))["refspec"])
                    _git(spec, "merge", "--no-ff", "--no-edit", "FETCH_HEAD")
                p = _run(command, spec["cwd"], check=False)
                if p.returncode:
                    bad = mid
                else:
                    good = mid
            _git(spec, "checkout", "--detach", head)
            return prs[bad - 1]
        first_bad = step("bisect", bisect)
    return {"status": "failed" if result["exit"] else "done", "summary": "gate failed" if result["exit"] else "gate passed",
            "chips": [{"text": "gate failed" if result["exit"] else "gate passed", "tone": "bad" if result["exit"] else "ok"}],
            "data": {"command": command, "tail": result["tail"], "first_bad_pr": first_bad}}
