"""Three disposable homes, installed release wrappers, real tmux and local ssh."""
from __future__ import annotations

from dataclasses import dataclass
import json
import fcntl
import platform
import shlex
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time

from tests import bootstrap
from airship.errors import EXIT
from airship import util
from airship.cli import catalog
from airship.host import procs

REPO = Path(__file__).resolve().parents[2]
OUT = Path(os.environ.get("AIRSHIP_E2E_OUT", REPO / "tests/e2e/out"))


def artifact(value):
    """Keep diagnostic artifacts free of unrelated process argv and login paths."""
    if isinstance(value, dict):
        return {k: ({"count": len(v)} if k == "procs" and isinstance(v, list) else artifact(v))
                for k, v in value.items()}
    if isinstance(value, list):
        return [artifact(v) for v in value]
    if isinstance(value, str):
        if value.startswith("{"):
            try:
                return json.dumps(artifact(json.loads(value)))
            except ValueError:
                pass
        if ".airship/bin/airship " in value:
            try:
                return shlex.join(artifact(shlex.split(value)))
            except ValueError:
                pass
        return value.replace(str(bootstrap.ORIGINAL_HOME), "/home/you").replace(platform.node(), "<host>")
    return value


def execute(argv, *, env, cwd, timeout=25):
    return subprocess.run(list(map(str, argv)), env=env, cwd=cwd, stdin=subprocess.DEVNULL,
                          capture_output=True, start_new_session=True, timeout=timeout)


def eventually(predicate, timeout=8):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        value = predicate()
        if value:
            return value
        time.sleep(.05)
    raise AssertionError("condition did not become true before timeout")


def stop_helpers(root):
    """Drain this cluster's process trees before removing files they can write.

    A detached move driver can fork a job after the first process snapshot.
    Re-scan until quiescent, retaining descendants even after reparenting, and
    compare process start identities before every signal to avoid PID reuse.
    """
    if root.parent.resolve() != Path("/tmp").resolve() or not root.name.startswith("at-"):
        raise AssertionError("helper teardown requires a disposable cluster root")
    roots = (str(root) + "/", str(root.resolve()) + "/")
    known = {}
    end = time.monotonic() + 10
    sig = signal.SIGTERM
    while True:
        table = procs.proc_table()
        owned = {}
        for row in table:
            if any(prefix in row["args"] for prefix in roots) or known.get(row["pid"]) == row["start"]:
                for child in procs.proc_tree(row["pid"], table):
                    if child["pid"] != os.getpid() and procs.pid_alive(child["pid"]):
                        owned[child["pid"]] = child["start"]
        if not owned:
            return
        if time.monotonic() >= end:
            raise AssertionError("cluster helpers did not stop: " + root.name)
        known.update(owned)
        current = {p["pid"]: p["start"] for p in procs.proc_table()}
        for pid, started in owned.items():
            if current.get(pid) == started:
                try:
                    os.kill(pid, sig)
                except ProcessLookupError:
                    pass
        time.sleep(.1)
        sig = signal.SIGKILL


@dataclass
class Envelope:
    rc: int
    body: dict
    events: list[dict]

    @property
    def data(self):
        return self.body.get("data")

    def expect(self, rc=0, code=None):
        assert self.rc == rc, artifact(self.body)
        if code:
            assert self.body["error"]["code"] == code, artifact(self.body)
        return self.data


class Host:
    def __init__(self, cluster, name, user):
        self.cluster, self.name = cluster, name
        self.home = cluster.root / name / "home" / user
        self.home.mkdir(parents=True)
        self.airship = self.home / ".airship"
        self.socket = f"{cluster.root.name}-{name}"
        self.foreign_socket = f"{self.socket}-foreign"
        self.env = {
            "HOME": str(self.home), "USER": user, "LOGNAME": user, "AIRSHIP_HOME": str(self.airship),
            "AIRSHIP_TMUX_SOCKET": self.socket, "TMUX_TMPDIR": str(cluster.root / "tmux"),
            "PATH": cluster.path, "LANG": "C.UTF-8", "TERM": "xterm-256color",
            "AIRSHIP_TEST": "1", "AIRSHIP_TEST_NO_SERVICES": "1", "AIRSHIP_E2E_CLUSTER": str(cluster.root),
            "AIRSHIP_MOVE_TRANSPORT_WINDOW_S": "5", "AIRSHIP_MOVE_VERIFY_S": "10",
            "AIRSHIP_MOVE_IDLE_WAIT_S": "10", "AIRSHIP_MOVE_INSTALL_TIMEOUT_S": "30",
            "PYTHONPATH": str(cluster.python_guard),
            "GIT_CONFIG_GLOBAL": str(self.home / ".gitconfig"), "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_TERMINAL_PROMPT": "0", "GIT_SSH_COMMAND": str(cluster.bin / "ssh"),
        }
        if os.environ.get("TEST_NATIVE_SANDBOX_ACTIVE"):
            self.env["TEST_NATIVE_SANDBOX_ACTIVE"] = "1"
        for folder, filename in ((".claude", ".credentials.json"), (".codex", "auth.json")):
            (self.home / folder).mkdir()
            (self.home / folder / filename).write_text("{}")
        (self.home / ".gitconfig").write_text('[user]\n name = Test User\n email = test@example.invalid\n')

    @property
    def wrapper(self):
        return self.airship / "bin/airship"

    def run(self, argv, *, timeout=25, env=None):
        args = list(argv)
        # --json before the passthrough boundary belongs to airship, not the child.
        boundary = args.index("--") if "--" in args else len(args)
        args.insert(boundary, "--json")
        cp = execute([self.wrapper, *args], env={**self.env, **(env or {})}, cwd=self.home, timeout=timeout)
        try:
            rows = [json.loads(line) for line in cp.stdout.splitlines()]
            final = rows[-1]
            assert final["schema"] == "airship/v1" and isinstance(final["ok"], bool)
            assert isinstance(final["warnings"], list)
            assert all(row["schema"] == "airship/v1" for row in rows)
            assert not util.schema_errors(catalog.load_schema("envelope"), final)
            if final["ok"]:
                assert cp.returncode == 0 and "data" in final
            else:
                error = final["error"]
                assert cp.returncode == EXIT[error["kind"]]
                assert all(key in error for key in ("code", "message", "hint"))
        except (ValueError, IndexError, KeyError, AssertionError) as exc:
            raise AssertionError(f"{self.name} {args}: rc={cp.returncode}\n{cp.stdout.decode(errors='replace')}\n{cp.stderr.decode(errors='replace')}") from exc
        record = {"host": self.name, "argv": args, "rc": cp.returncode, "envelopes": rows,
                  "stderr": cp.stderr.decode(errors="replace")}
        with (OUT / (self.cluster.framework + ".jsonl")).open("a") as stream:
            fcntl.flock(stream, fcntl.LOCK_EX)
            stream.write(json.dumps(artifact(record)) + "\n")
        return Envelope(cp.returncode, final, rows[:-1])

    def read(self, relative):
        path = self.airship / relative
        return json.loads(path.read_text()) if path.exists() else None

    def received(self, unit):
        path = self.airship / "units" / unit / "stub-received.jsonl"
        return [json.loads(line)["text"] for line in path.read_text().splitlines()] if path.exists() else []

    def tmux(self, *args, foreign=False):
        socket = self.foreign_socket if foreign else self.socket
        return execute([self.cluster.tmux, "-L", socket, "-f", os.devnull, *args], env=self.env, cwd=self.home)

    def start(self, name="worker", runtime="stub", *flags):
        result = self.run(["start", name, "--runtime", runtime, "--cwd", str(self.home), "--host", self.name, *flags])
        result.expect()
        eventually(lambda: self.read(f"units/{name}/stub-state.json"))
        # A TUI file precedes readiness; Codex also requires 20 seconds without output.
        self.run(["wait", name, "--until", "ready", "--timeout", "30s"], timeout=35).expect()
        return result.data


class Cluster:
    def __init__(self, framework="default"):
        if framework not in ("default", "none", "deleted"):
            raise ValueError("framework must be default, none or deleted")
        self.framework = framework
        self.tmp = tempfile.TemporaryDirectory(prefix="at-", dir="/tmp")
        self.root = Path(self.tmp.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.python_guard = self.root / "python"
        self.python_guard.mkdir()
        original_guard = Path(os.environ["PYTHONPATH"].split(os.pathsep)[0]) / "sitecustomize.py"
        (self.python_guard / "sitecustomize.py").write_text(original_guard.read_text() +
            "\nimport faulthandler,signal\nfaulthandler.register(signal.SIGUSR1, all_threads=True)\n")
        (self.root / "tmux").mkdir(mode=0o700)
        (self.root / "faults").mkdir()
        OUT.mkdir(exist_ok=True)
        self.tmux = shutil.which("tmux")
        if not self.tmux:
            raise AssertionError("make e2e requires tmux")
        prefixes = dict.fromkeys([str(self.bin), str(Path(sys.executable).parent), str(Path(self.tmux).parent), "/usr/bin", "/bin", "/usr/sbin", "/sbin"])
        self.path = os.pathsep.join(prefixes)
        self._scripts()
        self.hosts = {name: Host(self, name, "bob" if name == "box-c" else "you")
                      for name in ("box-a", "box-b", "box-c")}
        self.controller = self.hosts["box-a"]
        self._save_hosts()
        self._repos()

    def _repos(self):
        remote = self.root / "remotes/app.git"
        cp = execute(["git", "init", "--bare", "--initial-branch=main", remote], env=self.controller.env, cwd=self.root)
        assert cp.returncode == 0, cp.stderr
        for host in self.hosts.values():
            for args in (["init", "--initial-branch=main"], ["config", "core.hooksPath", os.devnull]):
                cp = execute(["git", *args], env=host.env, cwd=host.home)
                assert cp.returncode == 0, cp.stderr
            (host.home / "README.md").write_text("fixture workspace\n")
            (host.home / ".gitignore").write_text(".airship/\n.claude/\n.codex/\n.local/\n.gitconfig\n")
            cp = execute(["git", "add", "README.md", ".gitignore"], env=host.env, cwd=host.home)
            assert cp.returncode == 0, cp.stderr
            tree = execute(["git", "write-tree"], env=host.env, cwd=host.home).stdout.decode().strip()
            commit = execute(["git", "commit-tree", tree, "-m", "fixture"], env=host.env, cwd=host.home)
            assert commit.returncode == 0, commit.stderr
            cp = execute(["git", "update-ref", "refs/heads/main", commit.stdout.decode().strip()], env=host.env, cwd=host.home)
            assert cp.returncode == 0, cp.stderr
            for args in (["remote", "add", "origin", str(remote)], ["update-ref", "refs/remotes/origin/main", "HEAD"],
                         ["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"]):
                cp = execute(["git", *args], env=host.env, cwd=host.home)
                assert cp.returncode == 0, cp.stderr
        cp = execute(["git", "push", "origin", "main"], env=self.controller.env, cwd=self.controller.home)
        assert cp.returncode == 0, cp.stderr

    def _save_hosts(self):
        (self.root / "cluster.json").write_text(json.dumps({k: v.env for k, v in self.hosts.items()}))

    def _scripts(self):
        scripts = {"gh": (REPO / "tests/e2e/bin/gh").read_text().replace("#!/usr/bin/env python3", "#!" + sys.executable, 1), "ssh": (REPO / "tests/e2e/bin/ssh").read_text().replace("#!/usr/bin/env python3", "#!" + sys.executable, 1)}
        for runtime in ("claude", "codex"):
            scripts[runtime] = ("#!" + sys.executable + "\nimport os,sys\n"
                "if '--version' in sys.argv: print('3.0.0');sys.exit(0)\n"
                "if '--help' in sys.argv: print('--permission-mode (acceptEdits, dontAsk, auto)\\n--permission-prompts\\n--effort (low, medium, high, xhigh, max)\\n--approve-for-me');sys.exit(0)\n"
                "if sys.argv[1:3] == ['debug','models']:\n"
                " import json;print(json.dumps({'models':[{'slug':'stub-standard','context_window':200000,'effective_context_window_percent':95,'supported_reasoning_levels':[{'effort':e} for e in ('low','medium','high','xhigh','max')]}]}));sys.exit(0)\n"
                "if 'exec' in sys.argv and os.getenv('AIRSHIP_E2E_AGENT_WRITE') == '1':\n"
                " import pathlib,json;pathlib.Path('solution.txt').write_text('fixture fix\\n');print(json.dumps({'type':'item.completed','item':{'type':'command_execution','text':'sandbox denied fixture-check'}}))\n"
                "sys.path.insert(0,os.environ['AIRSHIP_HOME']+'/lib/airship.pyz')\n"
                "from airship.runtimes.stub.tui import main\n"
                "sys.exit(main(['--emulate'," + repr(runtime) + ",*sys.argv[1:]]))\n")
        scripts["notify-sink"] = ("#!" + sys.executable + "\nimport fcntl,pathlib,sys\n"
            "with (pathlib.Path.home()/'notify.jsonl').open('a') as f:\n"
            " fcntl.flock(f,fcntl.LOCK_EX);f.write(sys.stdin.read().rstrip()+'\\n')\n")
        # Defense in depth: test-mode deployment skips services; fake managers
        # also prevent a native launchd/systemd/cron call if that guard regresses.
        for name in ("launchctl", "systemctl", "crontab", "osascript", "notify-send"):
            scripts[name] = "#!/bin/sh\nexit 0\n"
        scripts["tmux"] = ("#!" + sys.executable + "\nimport fcntl,json,os,sys\n"
            "with open(os.environ['AIRSHIP_E2E_CLUSTER']+'/tmux.jsonl','a') as f:\n"
            " fcntl.flock(f,fcntl.LOCK_EX);f.write(json.dumps(sys.argv[1:])+'\\n')\n"
            "os.execv(" + repr(self.tmux) + ",[" + repr(self.tmux) + ",*sys.argv[1:]])\n")
        for name, content in scripts.items():
            path = self.bin / name
            path.write_text(content)
            path.chmod(0o700)

    def install(self):
        release = self.root / "release"
        cp = execute([sys.executable, REPO / "packaging/build_zipapp.py", "--out", release / "airship.pyz"],
                     env=self.controller.env, cwd=REPO)
        assert cp.returncode == 0, cp.stderr
        for host in self.hosts.values():
            cp = execute(["/bin/sh", REPO / "install.sh", "--from", release, "--python", sys.executable, "--no-init"], env=host.env, cwd=host.home)
            assert cp.returncode == 0, cp.stderr
            # Seed config so capability probes always resolve to fake executables,
            # including when platform.setup_env prepends common installation paths.
            self.configure(host, inventory=False)
            host.run(["init", "--no-scheduler", "--framework", "none" if self.framework == "none" else "default"]).expect()
            if self.framework == "deleted":
                shutil.rmtree(host.airship / "lib/frameworks/default")
        self.configure(self.controller, inventory=True)
        for host in self.hosts.values():
            if host is not self.controller:
                (host.airship / "config.json").unlink()
        self.controller.run(["config", "push", "--host", "all"]).expect()

    def configure(self, host, *, inventory):
        cfg = {"version": 1, "self": host.name, "framework": "none" if self.framework == "none" else "default",
               "tmux": {"watch": [host.foreign_socket]},
               "notify": {"desktop": False, "command": [str(self.bin / "notify-sink")]},
               "hosts": {name: {"ssh": name, "extra_path": [str(self.bin)], "slots": 8,
                                "heavy_slots": 4, "min_free_pct": 0, "min_disk_gb": 0}
                         for name in (self.hosts if inventory else [host.name])}}
        path = host.airship / "config.json"
        path.parent.mkdir(exist_ok=True)
        path.write_text(json.dumps(cfg))

    def close(self):
        # Preserve native receipts before teardown so delivery failures stay inspectable.
        receipts = {h.name: {unit.name: {"received": h.received(unit.name),
                    "state": h.read("units/" + unit.name + "/stub-state.json"),
                    "unit_state": h.read("state/" + unit.name + ".json"),
                    "decisions": [json.loads(p.read_text()) for p in (h.airship / "decisions").glob("*.json")],
                    "log": (h.airship / "logs/airship.log").read_text() if (h.airship / "logs/airship.log").exists() else ""}
                    for unit in (h.airship / "units").glob("*") if unit.is_dir()}
                    for h in self.hosts.values()}
        with (OUT / (self.framework + ".receipts.jsonl")).open("a") as stream:
            fcntl.flock(stream, fcntl.LOCK_EX)
            stream.write(json.dumps(artifact({"cluster": self.root.name, "hosts": receipts})) + "\n")
        # Kill only sockets in this cluster, before deleting any socket paths.
        for socket in (self.root / "tmux").rglob("*"):
            if socket.is_socket():
                execute([self.tmux, "-S", socket, "-N", "kill-server"], env=self.controller.env, cwd=self.root)
        stop_helpers(self.root)
        ssh_log = self.root / "ssh.log"
        if ssh_log.exists():
            with (OUT / "ssh.log").open("a") as stream:
                fcntl.flock(stream, fcntl.LOCK_EX)
                for row in ssh_log.read_text().splitlines():
                    stream.write(json.dumps(artifact(json.loads(row))) + "\n")
        self.tmp.cleanup()


class CopyLedger:
    """Observe live copies throughout a move; sampling failures fail the test."""
    def __init__(self, cluster, sid):
        self.cluster, self.sid = cluster, sid
        self.samples, self.errors = [], []
        self.stop = threading.Event()

    def __enter__(self):
        self.thread = threading.Thread(target=self._sample, daemon=True)
        self.thread.start()
        return self

    def _sample(self):
        while not self.stop.is_set():
            count = 0
            try:
                for host in self.cluster.hosts.values():
                    if self.stop.is_set():
                        return
                    cp = host.tmux("list-panes", "-a", "-F", "#{pane_dead} #{pane_id} #{@airship_sid}")
                    if cp.returncode and not any(message in cp.stderr for message in
                                                 (b"no server running", b"error connecting", b"no current target", b"no sessions")):
                        raise AssertionError(cp.stderr)
                    count += sum(line.split()[-1:] == [self.sid] and line.split()[0] == "0"
                                 for line in cp.stdout.decode().splitlines())
                self.samples.append(count)
            except Exception as exc:
                self.errors.append(exc)
                return
            self.stop.wait(.2)

    def __exit__(self, *exc):
        self.stop.set()
        # A sampler may be inside execute(), whose command timeout is 25s.
        # Stop before the next host and allow the in-flight command to finish.
        self.thread.join(timeout=26)
        assert not self.thread.is_alive(), "copy ledger did not stop"
        assert not self.errors, self.errors
        assert self.samples and max(self.samples) <= 1, self.samples


class TornReader:
    """Read shared JSON during concurrent CLI operations."""
    def __init__(self, cluster):
        self.cluster = cluster
        self.errors = []
        self.stop = threading.Event()

    def __enter__(self):
        self.thread = threading.Thread(target=self._read, daemon=True)
        self.thread.start()
        return self

    def _read(self):
        while not self.stop.is_set():
            for host in self.cluster.hosts.values():
                for directory in ("state", "decisions"):
                    for path in (host.airship / directory).glob("*.json"):
                        try:
                            json.loads(path.read_bytes())
                        except FileNotFoundError:
                            pass
                        except (OSError, ValueError) as exc:
                            self.errors.append((str(path), str(exc)))
            self.stop.wait(.01)

    def __exit__(self, *exc):
        self.stop.set()
        self.thread.join(timeout=5)
        assert not self.errors, self.errors
