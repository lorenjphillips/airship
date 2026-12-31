import json
import math
import os
import signal
import subprocess
import sys
import time

import psutil


def timeout(signum, frame):
    raise TimeoutError("fixture CLI read timed out")


def cpu(process):
    times = process.cpu_times()
    return times.user + times.system


def read(binary, service, command, name, names):
    watch = command == "watch"
    args = {
        "watch": ["status", "--watch", "--host", "local"],
        "show": ["show", name],
    }.get(command, [command])
    before = cpu(service)
    start = time.monotonic_ns()
    with subprocess.Popen(
        [binary, *args, "--json"], stdout=subprocess.PIPE, stdin=subprocess.DEVNULL
    ) as child:
        try:
            signal.alarm(40)
            data = child.stdout.readline() if watch else child.stdout.read()
            elapsed = time.monotonic_ns() - start
        finally:
            signal.alarm(0)
            if watch or sys.exc_info()[0]:
                os.kill(child.pid, signal.SIGKILL)
            _, status, usage = os.wait4(child.pid, 0)
            child.returncode = os.waitstatus_to_exitcode(status)
    spent = cpu(service) - before
    rss = service.memory_info().rss
    reply = json.loads(data)
    if not watch and (child.returncode or not reply["ok"]):
        raise RuntimeError(reply["error"])
    if command == "show":
        if reply["data"]["unit"]["name"] != name:
            raise ValueError("unexpected show target")
    else:
        if watch:
            host = reply["event"]["data"]
        elif command == "status":
            host = reply["data"]["hosts"][0]
        else:
            host = reply["data"]
        units = host["units"]
        if sorted(row["name"] for row in units) != list(names):
            raise ValueError(f"{command} returned unexpected unit set ({len(units)} rows)")
    peak = usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024)
    return {
        "wall_ms": elapsed / 1e6,
        "client_cpu_ms": (usage.ru_utime + usage.ru_stime) * 1000,
        "client_peak_MiB": peak / 2**20,
        "service_cpu_ms": spent * 1000,
        "service_MiB": rss / 2**20,
        "bytes": len(data),
    }


def idle_watch(binary, service):
    args = [binary, "status", "--watch", "--host", "local", "--interval", "2", "--json"]
    with subprocess.Popen(args, stdout=subprocess.PIPE, stdin=subprocess.DEVNULL) as child:
        try:
            signal.alarm(65)
            watcher = psutil.Process(child.pid)
            if json.loads(child.stdout.readline())["event"]["type"] != "host":
                raise ValueError("missing watch snapshot")
            rows = []
            while len(rows) < 20:
                start = time.monotonic_ns()
                client_before, service_before = cpu(watcher), cpu(service)
                while json.loads(child.stdout.readline())["event"]["type"] != "host_beat":
                    pass
                rows.append({
                    "interval_ms": (time.monotonic_ns() - start) / 1e6,
                    "client_cpu_ms": (cpu(watcher) - client_before) * 1000,
                    "client_MiB": watcher.memory_info().rss / 2**20,
                    "service_cpu_ms": (cpu(service) - service_before) * 1000,
                    "service_MiB": service.memory_info().rss / 2**20,
                })
            return rows
        finally:
            signal.alarm(0)
            child.kill()


def profile(binary, pid, *names):
    service = psutil.Process(int(pid))
    if os.environ.get("AIRSHIP_TEST") != "1" or service.exe() != os.path.realpath(binary):
        raise ValueError("expected fixture service")
    samples = {command: [] for command in ("show", "ls", "status", "watch")}
    for command in samples:
        read(binary, service, command, names[0], names)
    for name in names:
        for command, rows in samples.items():
            rows.append(read(binary, service, command, name, names))
    samples["idle_watch"] = idle_watch(binary, service)
    for command, rows in samples.items():
        print(command, len(rows), "p50/p95")
        for key in rows[0]:
            values = sorted(row[key] for row in rows)
            pair = [values[math.ceil(p * len(rows)) - 1] for p in (0.50, 0.95)]
            print(f"  {key} {pair[0]:.3f}/{pair[1]:.3f}")


if __name__ == "__main__":
    signal.signal(signal.SIGALRM, timeout)
    profile(*sys.argv[1:])
