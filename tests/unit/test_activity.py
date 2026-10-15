from unittest.mock import patch

from airship.core import activity, state
from airship.model import Unit, PaneRow, PaneView, Caps, Observation
from tests.unit.test_units import UnitFixture


class TestActivity(UnitFixture):
    def test_poll_reads_once_and_memoizes_ansi_and_plain_screens(self):
        u = self.launch()
        self.server.screens[u.pane_id] = "\x1b[2mtext\x1b[0m"
        with patch('airship.host.procs.proc_table', return_value=[]) as table:
            poll = activity.Poll.take()
            row = self.server.rows[u.pane_id]
            pv = poll.view(row)
            self.assertIs(pv, poll.view(row))
            self.assertEqual(pv.screen(), 'text')
            self.assertIn('\x1b[2m', pv.screen(escapes=True))
            self.assertEqual(pv.screen(), 'text')
            self.assertEqual(table.call_count, 1)
        captures = [args for verb, args in self.server.calls if verb == 'capture-pane']
        self.assertEqual(len(captures), 1)

    def test_capture_budget_degrades_and_marks_truncated(self):
        rows = [self.foreign.new_session('pane-' + str(i), ['/bin/sh'], cwd=self.cwd) for i in range(3)]
        poll = activity.Poll([], rows)
        poll.servers[self.foreign.socket_path] = self.foreign
        poll.budget = 1
        for row in rows:
            poll.view(row).screen()
        self.assertTrue(poll.truncated)
        self.assertEqual(poll.captured, 1)

    def test_activity_precedence_and_dialog(self):
        u = self.launch(role='orchestrator')
        row = self.server.rows[u.pane_id]
        poll = activity.Poll.take()
        st = state.get(u.name)
        self.server.screens[u.pane_id] = 'Do you want to proceed?\n1. Yes\n2. No'
        pv = poll.view(row)
        asks = [{'question': 'Choose a plan', 'created': 3}]
        act, obs = activity.unit_activity(u, pv, st, asks)
        self.assertEqual(act.activity, 'needs_you')
        self.assertIsNotNone(obs.blocked)
        self.assertEqual(activity.unit_activity(u, pv, {**st, 'move': {'since': 2}}, asks)[0].activity, 'moving')
        self.assertEqual(activity.unit_activity(u, pv, {**st, 'move': {}, 'phase': 'handoff'}, asks)[0].activity, 'refreshing')
        row.pane_dead = True
        self.assertEqual(activity.unit_activity(u, pv, {**st, 'phase': 'handoff'}, asks)[0].activity, 'stopped')

    def test_open_decisions_override_working_but_not_dialog(self):
        u = self.launch()
        self.server.screens[u.pane_id] = 'esc to interrupt'
        pv = activity.Poll.take().view(self.server.rows[u.pane_id])
        act, obs = activity.unit_activity(u, pv, state.get(u.name), [{'question': 'Pick', 'created': 11}])
        self.assertEqual(act.activity, 'asked')
        self.assertTrue(obs.turn_active)

    def test_exit_marker_and_dead_oneshot(self):
        u = self.launch(role='lane')
        row = self.server.rows[u.pane_id]
        self.server.screens[u.pane_id] = f'[airship: {u.name} exited (2) — airship restart {u.name}]'
        act, _ = activity.unit_activity(u, activity.Poll.take().view(row), state.get(u.name), [])
        self.assertEqual(act.activity, 'failed')
        row.pane_dead = True
        row.dead_status = 0
        self.assertEqual(activity.unit_activity(u, activity.Poll.take().view(row), state.get(u.name), [])[0].activity, 'done')

    def test_unknown_and_shell_or_program(self):
        u = self.launch()
        self.server.screens[u.pane_id] = ''
        act, _ = activity.unit_activity(u, activity.Poll.take().view(self.server.rows[u.pane_id]), state.get(u.name), [])
        self.assertEqual(act.activity, 'unknown')
        row = PaneRow('default', '/tmp/fake', 'scratch', 0, '%9', command='zsh')
        self.assertEqual(activity.pane_activity(PaneView(row))[0].activity, 'shell')
        row.command = 'node'
        self.assertEqual(activity.pane_activity(PaneView(row))[0].activity, 'running')

    def test_adopted_pid_identity_mismatch(self):
        u = self.launch()
        u.in_place = True
        u.pane_pid += 1
        act, _ = activity.unit_activity(u, activity.Poll.take().view(self.server.rows[u.pane_id]), state.get(u.name), [])
        self.assertEqual(act.activity, 'stopped')
        self.assertEqual(act.reason, 'adopted pane is gone')
