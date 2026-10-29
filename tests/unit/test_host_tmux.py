"""Tmux contract tests; every real server uses a disposable named socket."""
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest
import uuid
from pathlib import Path
from unittest import mock

from airship import errors, paths, store, util
from airship.host import server, tmux


class TmuxUnit(unittest.TestCase):
    def test_socket_ignores_current_tmux(self):
        with mock.patch.dict(os.environ, {"TMUX": "/foreign/socket,1,0", "TMUX_TMPDIR": "/tmp/probe"}):
            self.assertEqual(tmux.resolve_socket("default"), os.path.realpath(f"/tmp/probe/tmux-{os.getuid()}/default"))
            self.assertEqual(tmux.resolve_socket("/tmp/explicit"), os.path.realpath("/tmp/explicit"))

    def test_capture_drops_trailing_blank_rows_before_taking_the_tail(self):
        screen = "Working · esc to interrupt\n❯ Type a message\n" + "\n" * 30
        with mock.patch.object(tmux, "_checked", return_value=util.Proc(0, screen, "")):
            self.assertEqual(tmux._capture(["-L", "x"], "%1", 15, False, False), "Working · esc to interrupt\n❯ Type a message")
            self.assertEqual(tmux._capture(["-L", "x"], "%1", 1, False, False), "❯ Type a message")
            self.assertEqual(tmux._capture(["-L", "x"], "%1", None, False, False), screen.rstrip("\n"))

    def test_dead_status_waits_for_child_reaping_with_one_shared_budget(self):
        def snapshot(dead="1", status="", signal="", pid="42"):
            fields = {"pane_id": "%1", "pane_pid": pid, "pane_dead": dead,
                      "pane_dead_status": status, "pane_dead_signal": signal}
            line = "\t".join(fields.get(f, "") for f in tmux.PANE_FIELDS) + "\n"
            return util.Proc(0, line, "")

        cases = (
            ([snapshot(), snapshot(status="0")], True, 0, 1),
            ([snapshot(), snapshot(status="37")], True, 37, 1),
            ([snapshot(signal="TERM")], True, None, 0),
            # Older tmux has no signal field; unknown status must stay unknown.
            ([snapshot()] * 11, True, None, 10),
            # A concurrent respawn or removal must replace the earlier snapshot.
            ([snapshot(), snapshot(dead="0", pid="43")], False, None, 1),
            ([snapshot(), util.Proc(0, "", "")], None, None, 1),
            ([snapshot(), util.Proc(1, "", "no server running")], None, None, 1),
        )
        for responses, dead, status, sleeps in cases:
            with self.subTest(dead=dead, status=status, sleeps=sleeps):
                with mock.patch.object(tmux, "_invoke", side_effect=responses) as invoke, mock.patch.object(util, "sleep") as sleep:
                    rows = tmux._panes(["-L", "airship-test-unit"], "watched", "/tmp/disposable")
                self.assertEqual(invoke.call_count, len(responses))
                self.assertEqual(sleep.call_count, sleeps)
                if dead is None:
                    self.assertEqual(rows, [])
                else:
                    self.assertEqual(rows[0].pane_dead, dead)
                    self.assertEqual(rows[0].dead_status, status)

    def test_only_managed_reads_recover_lost_child_notifications(self):
        def snapshot(status):
            fields = {"pane_id": "%1", "pane_dead": "1", "pane_dead_status": status}
            return util.Proc(0, "\t".join(fields.get(f, "") for f in tmux.PANE_FIELDS) + "\n", "")

        for managed in (False, True):
            for pid in ("321", "0", "-1", "invalid"):
                with self.subTest(managed=managed, pid=pid):
                    server = (tmux.Server("airship-test-unit") if managed else
                              tmux.ForeignServer("watched", "/tmp/disposable"))
                    responses = [snapshot("")]
                    if managed:
                        responses.append(util.Proc(0, pid + "\n", ""))
                    responses.append(snapshot("23"))
                    with mock.patch.object(tmux, "_invoke", side_effect=responses) as invoke, mock.patch.object(util, "sleep"), mock.patch.object(os, "kill") as kill:
                        self.assertEqual(server.panes()[0].dead_status, 23)
                    if managed and pid == "321":
                        kill.assert_called_once_with(321, signal.SIGCHLD)
                    else:
                        kill.assert_not_called()
                    self.assertTrue(all(call.args[1][0] in tmux.READ_VERBS for call in invoke.call_args_list))

        # Server disappearance while recovering is a normal observation race.
        responses = [snapshot(""), util.Proc(0, "321\n", ""), util.Proc(1, "", "no server running")]
        with mock.patch.object(tmux, "_invoke", side_effect=responses), mock.patch.object(util, "sleep"), mock.patch.object(os, "kill", side_effect=ProcessLookupError):
            self.assertEqual(tmux.Server("airship-test-unit").panes(), [])

    def test_foreign_calls_are_read_only_and_explicit(self):
        calls = []
        def run(argv, **kwargs):
            calls.append(argv)
            return util.Proc(1, "", "no server running")
        with mock.patch.object(util, "_runner", run):
            s = tmux.ForeignServer("watched", "/tmp/missing-socket")
            self.assertFalse(s.running())
            self.assertEqual(s.panes(), [])
            self.assertIsNone(s.pane("%1"))
            self.assertEqual(s.show_option("%1", "@airship_unit"), "")
        self.assertTrue(all(a[1:3] == ["-S", os.path.realpath("/tmp/missing-socket")] for a in calls))
        self.assertTrue(all(a[4] in tmux.READ_VERBS for a in calls))
        for method in ("ensure", "send_text", "kill_session", "set_tags", "respawn"):
            self.assertFalse(hasattr(s, method))

    def test_adopted_handle_scope_and_tag_allowlist(self):
        calls = []
        def run(argv, **kwargs):
            calls.append((argv, kwargs))
            return util.Proc(0, "", "")
        s = tmux.ForeignServer("watched", "/tmp/missing-socket")
        with self.assertRaises(errors.AirshipError):
            tmux.AdoptedPane(s, "session:0")
        p = tmux.AdoptedPane(s, "%7")
        with mock.patch.object(util, "_runner", run):
            with self.assertRaises(errors.AirshipError):
                p.set_tags({"unit": "ok", "runtime": "forbidden"})
            self.assertEqual(calls, [])
            p.set_tags({"unit": "one", "origin": "adopted", "host": None})
            p.send_text(" a\n b ", enter=False)
            p.send_key("Escape", "C-c")
        for argv, _ in calls:
            if "-t" in argv:
                self.assertEqual(argv[argv.index("-t") + 1], "%7")
        load = next(c for c in calls if "load-buffer" in c[0])
        self.assertEqual(load[1]["input"], " a\n b ")
        self.assertFalse(any(a[-1] == "Enter" for a, _ in calls))

    def test_unique_paste_buffers_and_cleanup_on_failure(self):
        calls = []
        def run(argv, **kwargs):
            calls.append(argv)
            return util.Proc(1 if "paste-buffer" in argv else 0, "", "failed")
        with mock.patch.object(util, "_runner", run):
            for _ in range(2):
                with self.assertRaises(errors.AirshipError):
                    tmux.Server("airship-test-unit").send_text("%1", "hello")
        names = [a[a.index("-b") + 1] for a in calls if "load-buffer" in a]
        self.assertEqual(len(set(names)), 2)
        self.assertEqual(sum("delete-buffer" in a for a in calls), 2)
        self.assertFalse(any(a[-1] == "Enter" for a in calls))

    def test_attach_same_server_other_server_and_nesting(self):
        s = tmux.Server("airship-test-unit")
        with mock.patch.dict(os.environ, {"TMUX": s.socket_path + ",1,0"}):
            self.assertIn("switch-client", s.attach_argv("one"))
        with mock.patch.dict(os.environ, {"TMUX": "/other/server,1,0"}):
            with self.assertRaises(errors.AirshipError) as cm:
                s.attach_argv("one")
            self.assertEqual(cm.exception.code, "nested_attach")
            self.assertIn("attach-session", s.attach_argv("one", nest=True))

    def test_watch_disabled_deduplicated_and_excludes_managed(self):
        with mock.patch.object(tmux, "_settings", return_value={"socket": "airship-test-unit", "watch": []}):
            self.assertEqual(tmux.watched(), [])
        cfg = {"socket": "airship-test-unit", "watch": ["default", "default", "airship-test-unit", "/tmp/another"]}
        with mock.patch.object(tmux, "_settings", return_value=cfg):
            self.assertEqual([s.name for s in tmux.watched()], ["default", "another"])

    def test_login_shell_wrapper_unwrapping(self):
        with mock.patch.object(tmux.platform, "login_shell", return_value="/opt/bin/custom-shell"):
            self.assertEqual(tmux._shell_inner("custom-shell -l -c 'echo two words'"), "echo two words")
            self.assertEqual(tmux._shell_inner("/bin/bash -lc 'echo hello'"), "echo hello")
            self.assertEqual(tmux._shell_inner("program --config file"), "program --config file")
            self.assertEqual(tmux._shell_inner("'broken"), "'broken")

    def test_version_and_unquoting(self):
        with mock.patch.object(util, "_runner", return_value=util.Proc(0, "tmux 3.5a\n", "")):
            self.assertEqual(tmux.version(), (3, 5))
        self.assertEqual(tmux._unquote('"echo \\"x\\" \\$var"'), 'echo "x" $var')


@unittest.skipUnless(shutil.which("tmux"), "tmux is required")
class RealTmux(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="as-", dir="/tmp")
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.env = mock.patch.dict(os.environ, {"AIRSHIP_HOME": str(self.root / "home"),
                                               "TMUX_TMPDIR": str(self.root), "TMUX": ""})
        self.env.start()
        self.addCleanup(self.env.stop)
        self.sockets = []
        self.addCleanup(self.kill_servers)
        self.s = self.new_server()

    def new_server(self):
        s = tmux.Server("airship-test-" + uuid.uuid4().hex[:10])
        self.sockets.append(s)
        return s

    def kill_servers(self):
        for s in self.sockets:
            util.run(["tmux", *s._sock, "kill-server"])

    def wait(self, predicate):
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            value = predicate()
            if value:
                return value
            time.sleep(0.03)
        panes = self.s.panes()
        screens = [self.s.capture(p.pane_id) for p in panes]
        statuses = [self.s.display(p.pane_id, "#{pane_dead}|#{pane_dead_status}|#{pane_dead_signal}|#{pane_dead_time}") for p in panes]
        self.fail(f"timed out waiting for disposable pane: {panes!r}; screens={screens!r}; statuses={statuses!r}")

    def test_context_probe_and_worker_inherit_server_not_client_environment(self):
        from airship.host import _context
        with mock.patch.dict(os.environ, {"CONTEXT_PROBE": "service"}):
            self.s.ensure()
        result_file = self.root / "worker-result"
        with mock.patch.object(tmux, "Server", return_value=self.s), mock.patch.dict(os.environ, {"CONTEXT_PROBE": "shell"}):
            result = _context._run([sys.executable, "-c", "import os,sys;print(os.environ['CONTEXT_PROBE']);sys.stderr.write('classified');sys.exit(3)"])
            self.assertEqual((result.rc, result.out.strip(), result.err), (3, "service", "classified"))
            self.assertTrue(_context._spawn([sys.executable, "-c", "import os,sys;open(sys.argv[1],'w').write(os.environ['CONTEXT_PROBE'])", str(result_file)]))
            self.wait(result_file.exists)
            self.assertEqual(result_file.read_text(), "service")
            expired = _context._run([sys.executable, "-c", "import time;time.sleep(5)"], timeout=0.1)
            self.assertEqual(expired.rc, 124)
        self.assertEqual(list(paths.run_dir().glob("probe-*")), [])
        self.assertEqual(self.s.panes(), [])

    def test_empty_server_is_running_and_ensure_is_idempotent(self):
        self.assertFalse(self.s.running())
        st = self.s.ensure()
        self.assertTrue(st["running"])
        self.assertEqual(st["hosted_by"], "cli")
        self.assertTrue(self.s.running())
        self.assertEqual(self.s.panes(), [])
        self.assertEqual(self.s.ensure()["pid"], st["pid"])
        self.assertEqual(self.s.display("", "#{history-limit}"), "50000")

    def test_lifecycle_argv_cwd_environment_tags_and_instant_exit(self):
        cwd = self.root / "working space"
        cwd.mkdir()
        result = self.root / "result.json"
        argv = [sys.executable, "-c", "import os,sys,json;open(sys.argv[1],'w').write(json.dumps([sys.argv[2:],os.environ['PROBE'],os.getcwd()]))", str(result), "space word", "$(false)", "a'b", ""]
        row = self.s.new_session("probe", argv, cwd=str(cwd), env={"PROBE": "two words"},
                                 window_name="demo", tags={"unit": "probe", "origin": "launched"})
        self.assertEqual(row.server, "airship")
        self.wait(lambda: (p := self.s.pane(row.pane_id)) and p.pane_dead and p.dead_status is not None)
        self.assertEqual(json.loads(result.read_text()), [["space word", "$(false)", "a'b", ""], "two words", str(cwd.resolve())])
        dead = self.wait(lambda: (p := self.s.pane(row.pane_id)) and p.pane_dead and p.dead_status is not None and p)
        self.assertEqual(dead.dead_status, 0)
        self.assertEqual(dead.tags["unit"], "probe")
        self.assertEqual(dead.window_name, "demo")
        self.assertIn("space word", self.s.start_command(row.pane_id))
        self.assertTrue(self.s.has_session("probe"))
        self.assertFalse(self.s.has_session("pro"))
        self.s.set_tags(row.pane_id, {"origin": None, "host": "local"})
        self.assertNotIn("origin", self.s.pane(row.pane_id).tags)
        self.s.rename_session("probe", "renamed")
        self.assertFalse(self.s.has_session("probe"))
        self.assertTrue(self.s.has_session("renamed"))
        self.s.respawn(row.pane_id, ["/bin/sh", "-c", "printf 'new output\\n'"], cwd=str(self.root))
        self.wait(lambda: "new output" in self.s.capture(row.pane_id, lines=100))
        self.s.kill_session("renamed")
        self.s.kill_session("renamed")
        self.assertEqual(self.s.panes(), [])

    def test_exit_status_after_pty_closes_and_across_respawns(self):
        # Closing the slave PTY before exiting makes the EOF/SIGCHLD race
        # reproducible, rather than depending on an unlucky scheduler interleave.
        script = ("import os,signal,time;signal.signal(signal.SIGHUP,signal.SIG_IGN);"
                  "os.closerange(0,3);time.sleep(.15);os._exit(37)")
        row = self.s.new_session("exits", [sys.executable, "-c", script], cwd=str(self.root))
        dead = self.wait(lambda: (p := self.s.pane(row.pane_id)) and p.pane_dead and p.dead_status is not None and p)
        self.assertEqual(dead.dead_status, 37)
        for status in (0, 23, 0):
            self.s.respawn(row.pane_id, ["/bin/sh", "-c", f"exit {status}"])
            dead = self.wait(lambda: (p := self.s.pane(row.pane_id)) and p.pane_dead and p.dead_status is not None and p)
            self.assertEqual(dead.dead_status, status)
        # A signal death must remain unknown, never be reported as success.
        self.s.respawn(row.pane_id, ["/bin/sh", "-c", "kill -TERM $$"])
        dead = self.wait(lambda: (p := self.s.pane(row.pane_id)) and p.pane_dead and p)
        self.assertIsNone(dead.dead_status)

    def test_verbatim_bracketed_paste_into_one_foreign_pane(self):
        text = "  first line\nsecond\tline  "
        expected = b"\x1b[200~" + text.encode() + b"\x1b[201~\r"
        ready, output = self.root / "ready", self.root / "bytes"
        script = ("import os,sys,tty;tty.setraw(0);sys.stdout.write('\\x1b[?2004hpaste-ready');sys.stdout.flush();"
                  "open(sys.argv[1],'w').close();data=b''\n"
                  "while len(data)<int(sys.argv[3]): data+=os.read(0,4096)\n"
                  "open(sys.argv[2],'wb').write(data)")
        foreign_server = self.new_server()
        row = foreign_server.new_session("foreign", [sys.executable, "-c", script, str(ready), str(output), str(len(expected))], cwd=str(self.root))
        other = foreign_server.new_session("untouched", ["/bin/sh"], cwd=str(self.root))
        self.wait(ready.exists)
        # The child write and tmux consuming its terminal mode change are distinct.
        self.wait(lambda: "paste-ready" in foreign_server.capture(row.pane_id))
        watched = tmux.ForeignServer("foreign", foreign_server.socket_path)
        calls = []
        with mock.patch.object(tmux, "ARGV_HOOK", lambda sock, argv: calls.append((sock, argv))):
            self.assertTrue(watched.running())
            self.assertEqual(len(watched.panes()), 2)
            watched.display(row.pane_id, "#{pane_pid}")
            watched.show_option(row.pane_id, "@airship_unit")
            watched.capture(other.pane_id)
        self.assertTrue(all(a[0] in tmux.READ_VERBS for _, a in calls))
        adopted = tmux.AdoptedPane(watched, row.pane_id)
        adopted.set_tags({"unit": "adopted", "origin": "adopted", "host": "local"})
        adopted.send_text(text)
        self.wait(lambda: output.exists() and output.stat().st_size == len(expected))
        self.assertEqual(output.read_bytes(), expected)
        self.assertIsNone(watched.pane(other.pane_id).unit)
        self.assertEqual(watched.show_option(row.pane_id, "@airship_unit"), "adopted")
        self.assertEqual(util.run(["tmux", *foreign_server._sock, "list-buffers"]).out, "")

    def test_capture_lines_send_literal_and_unmanaged_split(self):
        row = self.s.new_session("shell", ["/bin/sh"], cwd=str(self.root))
        self.assertEqual(row.cwd, str(self.root.resolve()))
        self.s.send_text(row.pane_id, "printf 'one\\ntwo\\nthree\\n'", paste=False)
        self.wait(lambda: "three" in self.s.capture(row.pane_id).splitlines())
        self.assertLessEqual(len(self.s.capture(row.pane_id, lines=2).splitlines()), 2)
        self.assertEqual(self.s.capture(row.pane_id, lines=0), "")
        p = util.run(["tmux", *self.s._sock, "split-window", "-d", "-P", "-F", "#{pane_id}", "-t", row.pane_id, "/bin/sh"])
        self.assertTrue(p.ok, p.err)
        split = self.s.pane(p.out.strip())
        self.assertIsNone(split.unit)
        self.s.kill_pane(split.pane_id)
        self.s.kill_pane(split.pane_id)
        self.assertEqual(len(self.s.panes()), 1)

    def test_wildcard_only_sockets_and_no_managed_duplicate(self):
        self.s.ensure()
        other = self.new_server()
        other.ensure()
        (Path(self.s.socket_path).parent / "ordinary-file").touch()
        with mock.patch.object(tmux, "_settings", return_value={"socket": self.s.name, "watch": ["*", other.socket_path]}):
            watched = tmux.watched()
        self.assertEqual([s.socket_path for s in watched], [other.socket_path])
