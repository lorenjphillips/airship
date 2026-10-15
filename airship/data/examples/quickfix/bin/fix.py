"""Example standalone re-entrant runner; uses airship exec's keyed session record."""
import json
import os
import subprocess
import sys
from pathlib import Path


def _run():
    if len(sys.argv) > 1 and sys.argv[1] == "describe":
        json.load(sys.stdin)
        sys.stdout.write(json.dumps({"api": 1, "ok": True, "result": {"hooks": [], "version": "0.1.0"}}) + "\n")
        return
    for root in (Path(os.environ["AIRSHIP_HOME"]) / "lib/airship.pyz", *Path(__file__).resolve().parents):
        if root.is_file() and root.suffix == ".pyz" or (root / "airship/__init__.py").is_file():
            sys.path.insert(0, str(root))
            break
    from airship import store
    spec = store.read_json(os.environ["AIRSHIP_SPEC"])
    unit = Path(os.environ["AIRSHIP_UNIT_DIR"])
    check = spec["settings"]["check"]
    agent = subprocess.run([os.environ["AIRSHIP_BIN"], "exec", "--key", "agent", "--access", "write",
                            "--prompt-file", spec["prompt_file"], "--json"], stdin=subprocess.DEVNULL)
    if agent.returncode:
        status = "failed"
    else:
        subprocess.run(["git", "add", "-A"], check=True, stdin=subprocess.DEVNULL)
        dirty = subprocess.run(["git", "diff", "--cached", "--quiet"], stdin=subprocess.DEVNULL).returncode
        if dirty:
            subprocess.run(["git", "commit", "-qm", "fix: " + Path.cwd().name], check=True, stdin=subprocess.DEVNULL)
        status = "done" if subprocess.run(["sh", "-c", check], stdin=subprocess.DEVNULL).returncode == 0 else "failed"
    with store.locked(store.lock_path(unit / "result.json")):
        store.write_json(unit / "result.json", {"status": status, "summary": check + " after fix"})
    raise SystemExit(0 if status == "done" else 1)

if __name__ == "__main__":
    _run()
