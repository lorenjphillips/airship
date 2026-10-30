import os
import signal
import socket
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

from airship import util
from airship.host import procs
from tests.fakes import FakeClock


class ProcessTests(unittest.TestCase):
    def test_tree_order_cycle_and_ancestry(self):
        rows = [{"pid": p, "ppid": parent} for p, parent in [(1, 0), (8, 3), (5, 3), (3, 1), (9, 8), (7, 7)]]
        self.assertEqual([p["pid"] for p in procs.proc_tree(3, rows)], [3, 5, 8, 9])
        self.assertEqual(procs.ancestors(9, rows), [8, 3, 1])
        self.assertEqual(procs.proc_tree(11, rows), [])
        self.assertEqual(procs.ancestors(7, rows), [])
        self.assertEqual([p["pid"] for p in procs.proc_tree(7, rows)], [7])

    def test_ps_table_and_mac_cwds_files_ports(self):
        ps = "101 1 101 501 Mon Jan  5 10:20:30 2026 /bin/sh -c echo space word\nmalformed\n"
        def run(argv, **kwargs):
            if argv[0] == "ps":
                self.assertEqual(kwargs["env"]["LC_ALL"], "C")
                return util.Proc(0, ps, "")
            self.assertIn("-a", argv)
            if "cwd" in argv:
                return util.Proc(0, "p101\nn/tmp/working space\np102\nn/tmp/other\n", "")
            if "-iTCP" in argv:
                return util.Proc(0, "p101\nn127.0.0.1:3000\nn*:8080\nn[::1]:3000\n", "")
            return util.Proc(0, "p101\nn/tmp/open.jsonl\nn/tmp/open.jsonl\nn/tmp/other\nn/dev/tty\n", "")
        with mock.patch.object(procs, "_linux", return_value=False), mock.patch.object(util, "_runner", side_effect=run):
            rows = procs.proc_table()
            self.assertEqual(len(rows), 1)
            self.assertEqual(rows[0]["args"], "/bin/sh -c echo space word")
            self.assertEqual(rows[0]["comm"], "sh")
            self.assertGreater(rows[0]["start"], 0)
            self.assertEqual(procs.proc_cwds([101, 102]), {101: "/tmp/working space", 102: "/tmp/other"})
            self.assertEqual(procs.open_files([101], ".jsonl"), {101: ["/tmp/open.jsonl"]})
            self.assertEqual(procs.listening_ports([101]), {101: [3000, 8080]})

    def test_lsof_writable_keeps_only_files_open_for_writing(self):
        out = "p101\nf3\nar\nn/tmp/read.jsonl\nf4\nau\nn/tmp/both.jsonl\nf5\naw\nn/tmp/write.jsonl\n"
        with mock.patch.object(procs, "_linux", return_value=False), mock.patch.object(util, "_runner", return_value=util.Proc(0, out, "")):
            self.assertEqual(procs.open_files([101], writable=True), {101: ["/tmp/both.jsonl", "/tmp/write.jsonl"]})

    def test_empty_pid_selection_never_queries_every_process(self):
        with mock.patch.object(util, "run") as run:
            self.assertEqual(procs.proc_cwds([]), {})
            self.assertEqual(procs.open_files([]), {})
            self.assertEqual(procs.listening_ports([]), {})
            run.assert_not_called()

    def test_linux_procfs_exact_argv_files_cwd_and_listeners(self):
        with tempfile.TemporaryDirectory(prefix="airship-proc-") as directory:
            root = Path(directory)
            (root / "stat").write_text("cpu ignored\nbtime 1000\n")
            pid = root / "42"
            (pid / "fd").mkdir(parents=True)
            # stat fields 3..22; spaces and ')' in comm must not shift fields.
            fields = ["S", "1", "42", *(["0"] * 16), "500"]
            (pid / "stat").write_text("42 (worker ) name) " + " ".join(fields))
            (pid / "cmdline").write_bytes(b"/bin/demo\0space argument\0--flag=value\0")
            (pid / "cwd").symlink_to(root)
            (pid / "fd/1").symlink_to("/tmp/open.jsonl (deleted)")
            (pid / "fd/2").symlink_to("socket:[123]")
            (pid / "fd/3").symlink_to("pipe:[456]")
            (root / "net").mkdir()
            (root / "net/tcp").write_text("header\n0: 0100007F:1F90 00000000:0000 0A 0:0 0:0 0 0 0 123\n")
            (root / "net/tcp6").write_text("header\n0: 00000000000000000000000000000000:0BB8 0:0 0A 0:0 0:0 0 0 0 124\n")
            (pid / "fd/4").symlink_to("socket:[124]")
            with mock.patch.object(procs, "PROC", directory), mock.patch.object(procs, "_linux", return_value=True), mock.patch.object(os, "sysconf", return_value=100):
                rows = procs.proc_table()
                self.assertEqual(len(rows), 1)
                self.assertEqual(rows[0]["argv"], ["/bin/demo", "space argument", "--flag=value"])
                self.assertEqual(rows[0]["start"], 1005)
                self.assertEqual(rows[0]["pgid"], 42)
                self.assertEqual(procs.proc_cwds([42, 999]), {42: directory})
                self.assertEqual(procs.open_files([42]), {42: ["/tmp/open.jsonl"]})
                (pid / "fdinfo").mkdir()
                (pid / "fdinfo/1").write_text("pos:\t0\nflags:\t0100000\n")
                self.assertEqual(procs.open_files([42], writable=True), {})
                (pid / "fdinfo/1").write_text("pos:\t0\nflags:\t0102002\n")
                self.assertEqual(procs.open_files([42], writable=True), {42: ["/tmp/open.jsonl"]})
                self.assertEqual(procs.listening_ports([42]), {42: [3000, 8080]})
                self.assertFalse(procs._zombie(42))
                (pid / "stat").write_text("42 (worker) Z " + " ".join(fields[1:]))
                self.assertTrue(procs._zombie(42))

    def test_kill_leaves_first_escalation_and_return_survivors(self):
        prev = util.set_clock(FakeClock())
        self.addCleanup(util.set_clock, prev)
        killed = []
        alive = {20, 30}
        def kill(pid, sig):
            killed.append((pid, sig))
            if sig == signal.SIGTERM and pid == 30:
                alive.discard(pid)
            if sig == signal.SIGKILL:
                alive.discard(pid)
        with mock.patch.object(os, "kill", side_effect=kill), mock.patch.object(procs, "pid_alive", side_effect=lambda p: p in alive):
            self.assertEqual(procs.kill_pids([20, 30, 30, os.getpid(), 0], grace=0.2), [])
        self.assertEqual(killed, [(30, signal.SIGTERM), (20, signal.SIGTERM), (20, signal.SIGKILL)])

    def test_arg_values(self):
        self.assertEqual(procs.arg_value(["demo", "--dir", "space word"], "--dir"), "space word")
        self.assertEqual(procs.arg_value("demo --dir='space word'", "--dir"), "space word")
        self.assertEqual(procs.arg_value(["--other", "x", "--dir="], "--dir"), "")
        self.assertIsNone(procs.arg_value(["--directory", "x"], "--dir"))
        self.assertIsNone(procs.arg_value(["--dir"], "--dir"))

    def test_real_process_table_liveness_cwd_and_termination(self):
        child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(120)"], stdin=subprocess.DEVNULL,
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
        self.addCleanup(lambda: child.poll() is None and child.kill())
        self.addCleanup(lambda: child.poll() is None and child.wait(timeout=5))
        row = next(p for p in procs.proc_table() if p["pid"] == child.pid)
        self.assertEqual(row["ppid"], os.getpid())
        self.assertTrue(procs.pid_alive(child.pid))
        self.assertTrue(procs.proc_cwds([child.pid]).get(child.pid))
        self.assertEqual(procs.kill_pids([child.pid], grace=0.3), [])
        self.assertFalse(procs.pid_alive(child.pid))
        self.assertFalse(procs.pid_alive(-1))

    def test_real_listening_port_and_open_file(self):
        with tempfile.NamedTemporaryFile(prefix="airship-proc-") as fh, socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            listener.listen()
            port = listener.getsockname()[1]
            pid = os.getpid()
            self.assertIn(port, procs.listening_ports([pid]).get(pid, []))
            opened = procs.open_files([pid], Path(fh.name).name).get(pid, [])
            self.assertTrue(any(os.path.samefile(p, fh.name) for p in opened))
