"""Replace this JSON helper to adapt the default framework to a different forge."""
import json
import re
import subprocess
import sys


def _run(argv, data):
    return subprocess.run(["gh", *argv], cwd=data.get("cwd"), stdin=subprocess.DEVNULL,
                          capture_output=True, text=True, timeout=60)


def _call(op, data):
    repo = data.get("repo", {}).get("remote") or data.get("remote")
    ref = str(data.get("ref", ""))
    metadata = "number,title,body,url,headRefName,baseRefName,labels,createdAt,isDraft,reviewDecision,statusCheckRollup"
    if op == "issue-get":
        argv = ["issue", "view", ref, "--json", "number,title,body,labels,comments"]
    elif op == "pr-get":
        argv = ["pr", "view", ref, "--json", metadata + (",reviews,comments" if data.get("with_reviews") else "")]
    elif op in ("pr-list", "pr-merged-since"):
        argv = ["pr", "list", "--state", "merged" if op == "pr-merged-since" else "open", "--limit", "300", "--json", metadata + ",mergedAt"]
        if data.get("head"):
            argv += ["--head", data["head"]]
        if data.get("label"):
            argv += ["--label", data["label"]]
        if op == "pr-merged-since":
            argv += ["--search", "merged:>=" + data["since"]]
    elif op == "pr-create":
        argv = ["pr", "create", "--title", data["title"], "--body", data["body"], "--head", data["head"], "--base", data.get("base", "main")]
        if data.get("draft"):
            argv += ["--draft"]
        for label in data.get("labels", []):
            argv += ["--label", label]
    elif op in ("pr-comment", "pr-review"):
        argv = ["pr", "comment" if op == "pr-comment" else "review", ref, "--body", data["body"]]
        if op == "pr-review":
            argv += ["--comment"]
    elif op == "pr-fetch-refspec":
        if not ref.isdigit():
            raise ValueError("PR reference must be numeric")
        return {"refspec": f"refs/pull/{ref}/head"}
    else:
        raise ValueError("unknown forge operation: " + op)
    if repo:
        argv += ["--repo", repo]
    proc = _run(argv, data)
    warnings = []
    repaired = set()
    while proc.returncode and op == "pr-create":
        missing = next((label for label in data.get("labels", []) if label not in repaired
                        and any(f"{quote}{label}{quote} not found" in proc.stderr for quote in ("'", '"'))), None)
        if missing is None:
            break
        repaired.add(missing)
        create = ["label", "create", missing]
        if repo:
            create += ["--repo", repo]
        try:
            label_proc = _run(create, data)
            available = not label_proc.returncode or "already exists" in (label_proc.stderr + label_proc.stdout).lower()
        except (OSError, subprocess.TimeoutExpired):
            available = False
        if not available:
            # ASSUMED(Owner labeling is advisory; publishing completed work takes priority.)
            warning = f"PR opened without owner label {missing}: label creation failed."
            warnings.append(warning)
            index = next(i for i in range(len(argv) - 1) if argv[i:i + 2] == ["--label", missing])
            del argv[index:index + 2]
            body_index = argv.index("--body") + 1
            argv[body_index] += "\n\n## Label warning\n" + warning
        proc = _run(argv, data)
    if proc.returncode:
        raise RuntimeError(proc.stderr.strip() or "gh failed")
    if op in ("pr-create", "pr-comment", "pr-review"):
        url = proc.stdout.strip()
        match = re.search(r"/pull/(\d+)", url)
        result = {"url": url, "number": int(match.group(1)) if match else None}
        if warnings:
            result["warnings"] = warnings
        return result
    result = json.loads(proc.stdout)
    if op == "issue-get":
        result["comments"] = result.get("comments", [])[-20:]
        result["body"] = result.get("body", "")[:20000]
    return result


def _main():
    request = json.load(sys.stdin)
    if sys.argv[1] == "describe":
        sys.stdout.write(json.dumps({"api": 1, "ok": True, "result": {"hooks": [], "version": "1.0.0"}}) + "\n")
        return
    try:
        result = _call(sys.argv[1], request)
        sys.stdout.write(json.dumps(result) + "\n")
    except Exception as exc:
        sys.stdout.write(json.dumps({"error": str(exc)}) + "\n")
        raise SystemExit(1)

if __name__ == "__main__":
    _main()
