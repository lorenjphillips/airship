import unittest

from airship import errors
from airship.model import Envelope, LaunchSpec, PaneView, Unit
from tests.fakes import FakeProcs, FakeRuntime, FakeServer, FakeTransport


class TestFakeServer(unittest.TestCase):
    def test_lifecycle(self):
        s = FakeServer()
        self.assertFalse(s.running())
        row = s.new_session("planner", ["fake-agent"], cwd="/w", tags={"unit": "planner"})
        self.assertTrue(s.running() and s.has_session("planner"))
        with self.assertRaises(errors.AirshipError):
            s.new_session("planner", ["x"], cwd="/w")
        s.set_tags(row.pane_id, {"sid": "abc", "unit": None})
        self.assertEqual(s.pane(row.pane_id).tags, {"sid": "abc"})
        s.set_screen(row.pane_id, "\x1b[2mhint\x1b[0m\n> ")
        self.assertEqual(s.capture(row.pane_id), "hint\n> ")
        s.send_text(row.pane_id, "hello")
        self.assertEqual(s.sent, [(row.pane_id, "hello")])
        s.rename_session("planner", "lead")
        self.assertEqual(s.display(row.pane_id, "#{session_name}"), "lead")
        s.exit_pane(row.pane_id, 1)
        self.assertTrue(s.pane(row.pane_id).pane_dead)
        s.kill_session("lead")
        self.assertEqual(s.panes(), [])

    def test_installed_patches_managed(self):
        from airship.host import tmux
        s = FakeServer()
        with s.installed():
            self.assertIs(tmux.managed(), s)


class TestFakeRuntime(unittest.TestCase):
    def setUp(self):
        self.rt = FakeRuntime()
        self.s = FakeServer()
        self.row = self.s.new_session("u", ["fake-agent"], cwd="/w")

    def pv(self, screen):
        self.s.set_screen(self.row.pane_id, screen)
        return PaneView(row=self.row, capture=lambda p, escapes=False: self.s.capture(p))

    def test_gate(self):
        st = {"session_id": "s1"}
        idle = self.pv("ready\n> ")
        self.assertEqual(self.rt.ready_for_input(idle, st, self.rt.observe(idle, st, {})), "")
        busy = self.pv("thinking… esc to interrupt")
        self.assertEqual(self.rt.ready_for_input(busy, st, self.rt.observe(busy, st, {})), "working")
        draft = self.pv("> half typed")
        self.assertEqual(self.rt.ready_for_input(draft, st, self.rt.observe(draft, st, {})), "draft_in_input")
        dialog = self.pv("Bash(ls)\n1. Yes\n2. No\nDo you want to proceed?")
        obs = self.rt.observe(dialog, st, {})
        self.assertEqual((obs.activity, obs.blocked.kind, obs.blocked.options),
                         ("needs_you", "permission", ["Yes", "No"]))

    def test_permission_flags_never_loosen(self):
        self.assertEqual(self.rt.permission_argv("unattended", "ask"), ["--permission", "ask"])
        self.assertEqual(self.rt.permission_argv("ask", "unattended"), ["--permission", "ask"])

    def test_launch_and_parse_observed(self):
        spec = LaunchSpec(unit="u", role="agent", cwd="/w", unit_dir="/u", model="stub-small",
                          permission="ask", session_id="s1", prompt="go")
        plan = self.rt.launch(spec)
        self.assertEqual(self.rt.parse_observed(plan.argv),
                         {"model": "stub-small", "effort": None, "permission": "ask"})
        spec.model = None
        self.assertNotIn("--model", self.rt.launch(spec).argv)
        self.assertEqual(self.rt.carry_strategy(self.rt.session_ref(Unit("u", "h", session_id="s"), None), {})[0],
                         "resume")


class TestFakeTransport(unittest.TestCase):
    def test_down_flaky_and_installed(self):
        from airship import transport
        t = FakeTransport({"box-b": Envelope("version", "box-b", data={"version": "1"})})
        t.down.add("box-c")
        t.flaky["box-b"] = 1
        with t.installed():
            first = transport.call(None, "box-b", ["version"])
            second = transport.call(None, "box-b", ["version"])
            self.assertEqual(transport.classify(first), "unknown")
            self.assertEqual(transport.classify(second), "ok")
            res = transport.fanout(None, ["box-b", "box-c"], ["version"])
            self.assertEqual(res["box-c"].error["kind"], "unreachable")
            self.assertFalse(transport.ping(None, "box-c"))
        self.assertEqual([c[1] for c in t.calls if c[0] == "call"], ["box-b", "box-b", "box-b", "box-c"])


class TestFakeProcs(unittest.TestCase):
    def test_tree_and_ancestry(self):
        p = FakeProcs()
        p.add(100, 1, "tmux -L airship -D")
        p.add(200, 100, "zsh")
        p.add(300, 200, "fake-agent --resume s1", cwd="/w", files=["/w/rollout.jsonl"])
        p.add(400, 300, "node server.js", ports=[3000])
        table = p.proc_table()
        self.assertEqual([x["pid"] for x in p.proc_tree(200, table)], [200, 300, 400])
        self.assertEqual(p.ancestors(400, table), [300, 200, 100, 1])
        self.assertEqual(p.arg_value("fake-agent --resume s1", "--resume"), "s1")
        self.assertEqual(p.open_files([300], "rollout"), {300: ["/w/rollout.jsonl"]})
        self.assertEqual(p.listening_ports([400]), {400: [3000]})
        p.unkillable.add(400)
        self.assertEqual(p.kill_pids([300, 400]), [400])
        self.assertFalse(p.pid_alive(300))
        from airship.host import procs
        with p.installed():
            self.assertTrue(procs.pid_alive(400))
