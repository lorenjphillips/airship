import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

sys.path.insert(0, sys.argv[1])
import tests.bootstrap as bootstrap
from airship.cli.catalog import COMMANDS, SCHEMA_NAMES

cases = [["commands", "--all", "--json"], ["commands", "--json"], ["schema", "--json"], ["help", "--json"], ["version", "--json"]]
cases += [["schema", name, "--json"] for name in SCHEMA_NAMES]
cases += [["help", *spec.path, "--json"] for spec in COMMANDS]
results = []
for args in cases:
    with tempfile.TemporaryDirectory(dir=bootstrap.ROOT, prefix="reference-") as temporary:
        env = dict(os.environ)
        for key, relative in {
            "HOME": "home", "AIRSHIP_HOME": "home/.airship", "TMUX_TMPDIR": "tmux",
            "XDG_CONFIG_HOME": "home/.config", "XDG_CACHE_HOME": "home/.cache",
            "XDG_DATA_HOME": "home/.local/share", "XDG_STATE_HOME": "home/.local/state",
            "XDG_RUNTIME_DIR": "run", "XDG_CONFIG_DIRS": "config", "XDG_DATA_DIRS": "data",
            "CLAUDE_CONFIG_DIR": "home/.claude", "CODEX_HOME": "home/.codex",
        }.items():
            path = Path(temporary) / relative
            path.mkdir(parents=True, exist_ok=True, mode=0o700)
            env[key] = str(path)
        env["AIRSHIP_TEST_NO_SERVICES"] = "1"
        result = subprocess.run([sys.executable, "-m", "airship", *args], cwd=sys.argv[1], env=env,
                                stdin=subprocess.DEVNULL, capture_output=True, text=True,
                                timeout=15, start_new_session=True)
        if result.returncode:
            raise RuntimeError((args, result.returncode, result.stderr))
        results.append({"args": args, "exit": result.returncode, "envelope": json.loads(result.stdout)})
print(json.dumps(results))
