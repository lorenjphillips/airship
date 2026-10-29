"""Short jobs in the managed tmux server's environment and service bootstrap context."""
from __future__ import annotations

import json
import os
import shlex
import sys

from .. import paths, util
from . import tmux


# run-shell returns this job's stdout to its command client, never to a unit pane.
# Capture in memory so native account metadata never enters state or logs.
_CAPTURE = '''import json,subprocess,sys
try:
 p=subprocess.run(sys.argv[2:],stdin=subprocess.DEVNULL,capture_output=True,text=True,timeout=float(sys.argv[1]))
 result=[p.returncode,p.stdout,p.stderr]
except (OSError,subprocess.TimeoutExpired):
 result=[124,"",""]
sys.stdout.write(json.dumps(result))
'''


def _run(argv, *, timeout=8):
    server = tmux.Server()
    if not server.running():
        return util.run(argv, timeout=timeout)
    command = shlex.join([sys.executable, "-c", _CAPTURE, str(timeout), *argv])
    proc = tmux._invoke(server._sock, ["run-shell", command])
    if proc.ok:
        try:
            rc, out, err = json.loads(proc.out)
            return util.Proc(rc, out, err)
        except (ValueError, TypeError):
            pass
    # Never fall back to the calling shell when a managed server exists.
    return util.Proc(124, "", "Managed session context unavailable")


def _spawn(argv):
    server = tmux.Server()
    if not server.running():
        return False
    # Routing identity belongs to this install; account credentials and bootstrap
    # attribution belong to the server. Do not copy shell auth variables into it.
    env = {"AIRSHIP_HOME": str(paths.home())}
    for key in ("AIRSHIP_TEST", "AIRSHIP_TEST_NO_SERVICES"):
        if key in os.environ:
            env[key] = os.environ[key]
    command = shlex.join(["env", *(f"{k}={v}" for k, v in env.items()), *argv])
    proc = tmux._invoke(server._sock, ["run-shell", "-b", command + " </dev/null >/dev/null 2>&1"])
    if not proc.ok:
        raise OSError("Managed session context unavailable")
    return True
