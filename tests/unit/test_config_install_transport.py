"""Transport tests run only the isolated SSH shim, never an SSH client."""
import concurrent.futures
import io
import json
import queue
import threading
import os
from pathlib import Path
import shlex
import shutil
import sys
import tempfile
import time
import unittest
from unittest import mock

from airship import config, errors, paths, transport
from airship.model import Envelope

ROOT = Path(__file__).resolve().parents[2]
REMOTE = '''#!PYTHON
import json,os,sys,time
args=sys.argv[1:]
cmd=args[0]
if cmd == 'timeout': time.sleep(2)
if cmd == 'broken': sys.exit(255)
if cmd == 'garbage': print('not JSON'); sys.exit(0)
if cmd == 'send': sys.stdout.buffer.write(bytes(range(256))*1024); sys.exit(0)
if cmd == 'stream':
 print(json.dumps({'event':'progress','data':1}),flush=True)
 time.sleep(.1)
 print(json.dumps({'event':'progress','data':2}),flush=True)
if cmd == 'control':
 print(json.dumps({'event':'ready'}),flush=True)
 for line in sys.stdin:
  print(json.dumps({'event':'control','text':line.rstrip()}),flush=True)
 sys.exit(0)
if cmd in ('echo', 'attach'): data={'args':args,'stdin':sys.stdin.read(),'caller':os.getenv('AIRSHIP_CALLER'),'client':os.getenv('AIRSHIP_CLIENT'),'forwarded':os.getenv('AIRSHIP_FORWARDED'),'term':os.getenv('TERM')}
elif cmd == 'recv':
 import hashlib
 b=sys.stdin.buffer.read();data={'length':len(b),'sha':hashlib.sha256(b).hexdigest()}
else: data={}
ok=cmd!='refused'
print(json.dumps({'ok':ok,'schema':'airship/v1','command':cmd,'host':os.getenv('FAKE_ID'),'data':data,'error':None if ok else {'kind':'refused','code':'requirement_missing','message':'test refusal'}}),flush=True)
sys.exit(6 if not ok else 0)
'''


class TestTransport(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="airship-ssh-")
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        shim = self.root / "shim"
        shim.mkdir()
        (shim / "ssh").write_text((ROOT / "tests/fakes/ssh.py").read_text().replace("#!/usr/bin/env python3", f"#!{sys.executable}", 1))
        (shim / "ssh").chmod(0o755)
        mapping = {}
        for host in ("box-a", "box-b"):
            login = self.root / host
            binary = login / ".airship/bin/airship"
            binary.parent.mkdir(parents=True)
            binary.write_text(REMOTE.replace("#!PYTHON", f"#!{sys.executable}"))
            binary.chmod(0o755)
            mapping[host] = {"home": str(login), "env": {"FAKE_ID": host}}
        mapping["down"] = {"down": True}
        self.mapping = self.root / "hosts.json"
        self.mapping.write_text(json.dumps(mapping))
        env = {"AIRSHIP_HOME": str(self.root / "a"), "AIRSHIP_TEST": "1", "AIRSHIP_SSH_HOSTS": str(self.mapping),
               "PATH": str(shim) + os.pathsep + os.environ["PATH"]}
        self.patch = mock.patch.dict(os.environ, env)
        self.patch.start()
        self.addCleanup(self.patch.stop)
        os.environ.pop("AIRSHIP_FORWARDED", None)
        self.cfg = config.Config(raw={"self": "desk", "hosts": {"desk": {}, "box-a": {"ssh": "box-a"}, "box-b": {"ssh": "box-b"}, "down": {"ssh": "down"}}})
        self.previous = transport.local_dispatch()
        self.addCleanup(transport.set_local_dispatch, self.previous)

    def test_ssh_flags_environment_and_shell_quoting(self):
        caller = '{"kind":"unit","unit":"example"}'
        with mock.patch.dict(os.environ, {"AIRSHIP_CALLER": caller, "AIRSHIP_CLIENT": "app"}):
            argv = transport.ssh_argv(self.cfg, "box-a", ["echo", "a b", "x'\n$HOME; echo unsafe"])
            result = transport.call(self.cfg, "box-a", ["echo", "a b", "x'\n$HOME; echo unsafe"], input="two\nlines")
        self.assertIn("BatchMode=yes", argv)
        self.assertIn("ControlMaster=auto", argv)
        self.assertTrue(any(a.startswith("ControlPath=") for a in argv))
        self.assertTrue(result.ok, result.error)
        self.assertEqual(result.data["args"][1:-1], ["a b", "x'\n$HOME; echo unsafe"])
        self.assertEqual(result.data["stdin"], "two\nlines")
        self.assertEqual(result.data["caller"], caller)
        self.assertEqual(result.data["forwarded"], "1")
        self.assertEqual(result.data["client"], "app")
        self.assertNotIn("--json", shlex.split(transport.ssh_argv(self.cfg, "box-a", ["attach", "unit"], tty=True)[-1]))

    def test_remote_attach_terminal_probe_preserves_or_falls_back(self):
        probe = self.root / "shim/infocmp"
        for status, expected in ((0, "xterm-ghostty"), (1, "xterm-256color"), (127, "xterm-256color")):
            with self.subTest(status=status):
                probe.write_text(f'#!/bin/sh\n[ "$1" = xterm-ghostty ] || exit 9\nexit {status}\n')
                probe.chmod(0o755)
                with mock.patch.dict(os.environ, {"TERM": "xterm-ghostty", "AIRSHIP_CLIENT": "app"}):
                    argv = transport.ssh_argv(self.cfg, "box-a", ["attach", "unit name", "--nest"], tty=True)
                    result = transport.subprocess.run(argv, stdin=transport.subprocess.DEVNULL,
                        capture_output=True, text=True, timeout=5)
                self.assertEqual(argv[1], "-t")
                self.assertEqual(result.returncode, 0, result.stderr)
                data = json.loads(result.stdout)["data"]
                self.assertEqual(data["term"], expected)
                self.assertEqual(data["args"], ["attach", "unit name", "--nest"])
                self.assertEqual(data["client"], "app")
                self.assertEqual(data["forwarded"], "1")

    def test_call_closes_stdin_and_classifies_failures(self):
        self.assertEqual(transport.call(self.cfg, "box-a", ["echo"]).data["stdin"], "")
        for command in ("broken", "garbage"):
            result = transport.call(self.cfg, "box-a", [command])
            self.assertEqual(transport.classify(result), "unknown")
        self.assertEqual(transport.classify(transport.call(self.cfg, "box-a", ["refused"])), "refused")
        self.assertEqual(transport.classify(transport.call(self.cfg, "down", ["echo"])), "unknown")
        self.assertEqual(transport.classify(transport.call(self.cfg, "box-a", ["timeout"], timeout=.1)), "unknown")

    def test_local_dispatch_is_in_process(self):
        calls = []
        def dispatch(argv, overrides):
            calls.append((argv, overrides))
            return Envelope(command="local", host="desk", data={"local": True})
        transport.set_local_dispatch(dispatch)
        with mock.patch.object(transport.subprocess, "run", side_effect=AssertionError("no subprocess")):
            result = transport.call(self.cfg, "desk", ["version"], input=b"hello")
        self.assertTrue(result.data["local"])
        self.assertEqual(calls[0][1]["stdin"].read(), b"hello")
        transport.set_local_dispatch(None)
        self.assertFalse(transport.call(self.cfg, "desk", ["version"]).ok)

    def test_forwarded_never_forwards_again(self):
        with mock.patch.dict(os.environ, {"AIRSHIP_FORWARDED": "1"}), mock.patch.object(transport.subprocess, "run", side_effect=AssertionError()):
            for argv in (["echo"], ["version"], ["host", "check", "box-b"],
                         ["doctor", "--mesh"], ["doctor", "--repair"], ["doctor", "--canary"],
                         ["doctor", "--host", "box-b"], ["doctor", "--host", "all"]):
                with self.subTest(argv=argv):
                    result = transport.call(self.cfg, "box-a", argv)
                    self.assertFalse(result.ok)
                    self.assertEqual(result.error["kind"], "usage")
                    self.assertEqual(result.error["code"], "bad_args")
            self.assertFalse(transport.call(self.cfg, "box-a", ["doctor"], input=b"payload").ok)
            self.assertFalse(transport.stream(self.cfg, "box-a", ["echo"], on_event=lambda e: None).ok)
            self.assertFalse(transport.stream(self.cfg, "box-a", ["doctor"], on_event=lambda e: None).ok)

    def test_forwarded_plain_doctor_is_a_terminal_read_only_hop(self):
        with mock.patch.dict(os.environ, {"AIRSHIP_FORWARDED": "1"}):
            result = transport.call(self.cfg, "box-a", ["doctor"])
            down = transport.call(self.cfg, "down", ["doctor"])
        self.assertTrue(result.ok, result.error)
        self.assertEqual(down.error["kind"], "unreachable")

    def test_stream_events_arrive_before_completion(self):
        events = []
        began = time.monotonic()
        result = transport.stream(self.cfg, "box-a", ["stream"], on_event=lambda e: events.append((e, time.monotonic())), timeout=5)
        self.assertTrue(result.ok, result.error)
        self.assertEqual([e[0]["data"] for e in events], [1, 2])
        self.assertGreater(events[1][1] - events[0][1], .05)
        failed = transport.stream(self.cfg, "box-a", ["timeout"], on_event=lambda e: None, timeout=.1)
        self.assertFalse(failed.ok)

    def test_stream_control_stays_open_and_cancel_reaps_process(self):
        ready, refreshed, cancel = threading.Event(), threading.Event(), threading.Event()
        control = queue.Queue()
        processes = []
        popen = transport.subprocess.Popen
        def launch(*a, **kw):
            proc = popen(*a, **kw)
            processes.append(proc)
            return proc
        def received(event):
            if event.get('event') == 'ready':
                ready.set()
            if event.get('text') == 'refresh':
                refreshed.set()
        with mock.patch.object(transport.subprocess, 'Popen', side_effect=launch), concurrent.futures.ThreadPoolExecutor(1) as pool:
            result = pool.submit(transport.stream, self.cfg, 'box-a', ['control'],
                                 on_event=received, input=control, cancel=cancel, timeout=5)
            try:
                self.assertTrue(ready.wait(3))
                self.assertFalse(result.done())
                control.put('refresh\n')
                self.assertTrue(refreshed.wait(3))
            finally:
                cancel.set()
            began = time.monotonic()
            self.assertFalse(result.result(timeout=2).ok)
            self.assertLess(time.monotonic() - began, 1)
        self.assertTrue(processes)
        self.assertIsNotNone(processes[0].poll())

    def test_parallel_fanout_keeps_partial_results_in_inventory_order(self):
        result = transport.fanout(self.cfg, ["box-a", "down", "box-b"], ["echo"])
        self.assertEqual(list(result), ["box-a", "down", "box-b"])
        self.assertTrue(result["box-a"].ok)
        self.assertFalse(result["down"].ok)
        self.assertTrue(result["box-b"].ok)
        self.assertEqual(transport.fanout(self.cfg, [], ["echo"]), {})

    def test_binary_pipe_has_no_text_conversion(self):
        import hashlib
        source, dest = transport.pipe(self.cfg, "box-a", ["send"], "box-b", ["recv"], timeout=5)
        self.assertTrue(source.ok, source.error)
        self.assertTrue(dest.ok, dest.error)
        self.assertEqual(dest.data["length"], 256 * 1024)
        self.assertEqual(dest.data["sha"], hashlib.sha256(bytes(range(256)) * 1024).hexdigest())
        source, dest = transport.pipe(self.cfg, "box-a", ["timeout"], "box-b", ["recv"], timeout=.1)
        self.assertFalse(source.ok)
        self.assertFalse(dest.ok)

    def test_local_end_of_pipe_runs_in_process(self):
        def dispatch(argv, overrides):
            overrides["stdout"].write(bytes(range(256)) * 1024)
            return Envelope(command="send", host="desk", data={})
        transport.set_local_dispatch(dispatch)
        with mock.patch.object(paths, "self_argv", side_effect=AssertionError("local endpoints stay in process")):
            source, dest = transport.pipe(self.cfg, "desk", ["send"], "box-b", ["recv"], timeout=5)
        self.assertTrue(source.ok)
        self.assertEqual(dest.data["length"], 256 * 1024)

    def test_long_control_path_uses_private_recorded_fallback(self):
        with mock.patch.dict(os.environ, {"AIRSHIP_HOME": str(self.root / ("x" * 100))}), mock.patch.object(transport.tempfile, "gettempdir", return_value=str(self.root / "tmp")):
            path = transport.ssh_argv(self.cfg, "box-a", ["version"])
            control = next(p.split("=", 1)[1] for p in path if p.startswith("ControlPath="))
            self.assertIn(f"airship-{os.getuid()}", control)
            self.assertEqual(Path(control).parent.stat().st_mode & 0o777, 0o700)
            rows = json.loads(paths.install_file().read_text())["outside"]
            self.assertEqual(rows[0]["kind"], "ssh_control")

    def test_refuses_invalid_alias(self):
        self.cfg.raw["hosts"]["box-a"]["ssh"] = "-oProxyCommand=unsafe"
        with self.assertRaises(errors.AirshipError):
            transport.ssh_argv(self.cfg, "box-a", ["version"])

    def test_classification(self):
        self.assertEqual(transport.classify(Envelope("x", "h", data={})), "ok")
        self.assertEqual(transport.classify(Envelope("x", "h", ok=False, error={"kind": "internal"})), "failed")
        self.assertEqual(transport.classify(None), "unknown")
