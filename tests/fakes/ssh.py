#!/usr/bin/env python3
"""SSH shim: execute the remote shell command in an isolated fake login home.

AIRSHIP_TEST=1 and AIRSHIP_SSH_HOSTS=<JSON mapping file> are required. Each alias maps to
{home, env?, down?, exit?, delay?}. Put an executable copy of this file at <shim-dir>/ssh.
"""
import json
import os
from pathlib import Path
import subprocess
import sys
import time


def main():
    if os.environ.get("AIRSHIP_TEST") != "1":
        return 255
    args = sys.argv[1:]
    control = False
    while args and args[0].startswith("-"):
        flag = args.pop(0)
        if flag in ("-o", "-O", "-p", "-i", "-l", "-S"):
            if flag == "-O":
                control = True
            if not args:
                return 255
            args.pop(0)
    if control:
        return 0
    if len(args) != 2:
        return 255
    alias, command = args
    mapping = json.loads(Path(os.environ["AIRSHIP_SSH_HOSTS"]).read_text())
    host = mapping.get(alias)
    if not host or host.get("down"):
        sys.stderr.write("fake host is unreachable\n")
        return 255
    if host.get("delay"):
        time.sleep(host["delay"])
    if "exit" in host:
        return host["exit"]
    env = dict(os.environ)
    # SSH starts with the destination's environment, not the controller's home or caller hint.
    for key in list(env):
        if key.startswith("AIRSHIP_") and key not in ("AIRSHIP_TEST", "AIRSHIP_SSH_HOSTS"):
            env.pop(key)
    env.update(HOME=host["home"], AIRSHIP_HOME=str(Path(host["home"]) / ".airship"))
    env.update(host.get("env", {}))
    return subprocess.call(["/bin/sh", "-c", command], cwd=host["home"], env=env)


if __name__ == "__main__":
    sys.exit(main())
