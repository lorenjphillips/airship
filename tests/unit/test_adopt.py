from unittest.mock import patch

from airship import paths, store, errors
from airship.core import adopt, activity, units, history, state, others, tick
from tests.unit.test_units import UnitFixture


class TestAdopt(UnitFixture):
    def test_other_row_and_in_place_adopt_release(self):
        row = self.foreign_pane()
        rows = others.other_rows(activity.Poll.take())
        self.assertEqual(rows[0]['runtime'], 'fake')
        self.assertTrue(rows[0]['adoptable']['in_place'])
        self.foreign.calls.clear()
        u = adopt.adopt(self.ctx, 'default:' + row.pane_id)
        self.assertTrue(u.in_place)
        self.assertFalse(u.caps.restart)
        self.assertEqual(state.get(u.name)['pane_pid'], row.pane_pid)
        self.assertEqual([v for v, _ in self.foreign.calls if v not in ('capture-pane',)], ['set-option'])
        self.assertEqual(others.other_rows(activity.Poll.take()), [])
        result = adopt.release(self.ctx, u.name)
        self.assertEqual(result['pane'], row.pane_id)
        self.assertIsNotNone(self.foreign.pane(row.pane_id))
        self.assertEqual(len(others.other_rows(activity.Poll.take())), 1)

    def test_missing_session_and_role_mode_validation(self):
        row = self.foreign_pane()
        with patch.object(self.rt, 'session_id', return_value=None):
            self.assertCode('not_adoptable', adopt.adopt, self.ctx, 'default:' + row.pane_id)
        self.assertCode('role_requires_reparent', adopt.adopt, self.ctx, 'default:' + row.pane_id,
                        role='orchestrator', mode='in_place')
        self.assertCode('invalid_value', adopt.adopt, self.ctx, 'default:' + row.pane_id, wait=14401)

    def test_reparent_preserves_session_and_kills_only_runtime_subtree(self):
        row = self.foreign_pane()
        with patch('airship.host.procs.kill_pids', return_value=[]) as kill:
            u = adopt.adopt(self.ctx, 'default:' + row.pane_id, name='managed', role='orchestrator')
        self.assertFalse(u.in_place)
        self.assertTrue(u.caps.restart)
        self.assertEqual(u.session_id, 'known-session')
        self.assertEqual(kill.call_args.args[0], [row.pane_pid + 1])
        self.assertIsNotNone(self.foreign.pane(row.pane_id))
        self.assertEqual(history.records()[0].adopted_as, u.name)
        self.assertEqual(u.origin, 'adopted')
        self.assertEqual(self.rt.launched[-1].permission, 'ask')

    def test_pending_apply_never_replaces_an_unresumable_adopted_conversation(self):
        row = self.foreign_pane()
        u = adopt.adopt(self.ctx, 'default:' + row.pane_id, name='managed', role='orchestrator')
        self.server.screens[u.pane_id] = '> '
        state.update(u.name, pending={'model': 'stub-large', 'apply': 'idle'}, state='idle')
        before = state.get(u.name)
        files = {p: p.read_bytes() for p in paths.unit_dir(u.name).iterdir() if p.is_file()}
        records = history.records()
        self.rt.missing_transcripts.add(u.session_id)
        self.server.calls.clear()
        result = tick.tick(self.ctx, fast=True)
        self.assertEqual(result, [{'unit': u.name, 'step': 'apply', 'result': 'restart needed',
            'detail': 'restart needed: the conversation cannot be resumed safely; unit left running'}])
        self.assertEqual(state.get(u.name), before)
        self.assertEqual(history.records(), records)
        self.assertFalse(any(verb == 'respawn-pane' for verb, _ in self.server.calls))
        for p, content in files.items():
            self.assertEqual(p.read_bytes(), content)

    def test_pending_apply_resumes_reparented_unit_on_same_conversation(self):
        row = self.foreign_pane()
        u = adopt.adopt(self.ctx, 'default:' + row.pane_id, name='managed', role='orchestrator')
        self.server.screens[u.pane_id] = '> '
        state.update(u.name, pending={'model': 'stub-large', 'apply': 'idle'}, state='idle')
        result = tick.tick(self.ctx, fast=True)
        self.assertEqual(result[0]['result'], 'restarted')
        self.assertEqual(state.get(u.name)['session_id'], u.session_id)
        self.assertEqual(self.rt.launched[-1].resume_id, u.session_id)
        self.assertEqual(state.get(u.name)['origin'], 'adopted')
        self.assertIsNone(state.get(u.name)['pending'])

    def test_pending_apply_leaves_adopted_unit_alive_without_saved_launch_spec(self):
        row = self.foreign_pane()
        u = adopt.adopt(self.ctx, 'default:' + row.pane_id, name='managed', role='orchestrator')
        self.server.screens[u.pane_id] = '> '
        state.update(u.name, pending={'permissions': 'ask', 'apply': 'idle'}, state='idle')
        (paths.unit_dir(u.name) / 'spec.json').unlink()
        before = state.get(u.name)
        self.server.calls.clear()
        result = tick.tick(self.ctx, fast=True)
        self.assertEqual(result[0]['result'], 'restart needed')
        self.assertEqual(state.get(u.name), before)
        self.assertFalse(any(verb == 'respawn-pane' for verb, _ in self.server.calls))

    def test_busy_dialog_and_draft_reparent_gates_and_force(self):
        row = self.foreign_pane()
        for screen, code in [('esc to interrupt', 'busy'), ('Do you want to proceed?', 'dialog_open'), ('> unfinished', 'busy')]:
            self.foreign.screens[row.pane_id] = screen
            with self.assertRaises(errors.AirshipError) as caught:
                adopt.adopt(self.ctx, 'default:' + row.pane_id, name='managed', mode='reparent')
            self.assertEqual(caught.exception.kind, 'not_ready')
        u = adopt.adopt(self.ctx, 'default:' + row.pane_id, name='managed', mode='reparent', force=True)
        self.assertEqual(u.session_id, 'known-session')

    def test_stop_in_place_preserves_shell_and_pane(self):
        row = self.foreign_pane()
        u = adopt.adopt(self.ctx, 'default:' + row.pane_id)
        with patch('airship.host.procs.kill_pids', return_value=[]) as kill:
            units.stop(self.ctx, u.name)
        self.assertEqual(kill.call_args.args[0], [row.pane_pid + 1])
        self.assertIsNotNone(self.foreign.pane(row.pane_id))
        self.assertCode('not_adoptable', units.restart, self.ctx, u.name)

    def test_reused_foreign_pane_never_killed_or_retagged(self):
        row = self.foreign_pane()
        u = adopt.adopt(self.ctx, 'default:' + row.pane_id)
        row.pane_pid += 100
        self.foreign.calls.clear()
        loaded = units.find(u.name)
        self.assertEqual(loaded.pane_pid, u.pane_pid)
        with patch('airship.host.procs.kill_pids', return_value=[]) as kill:
            units.close(self.ctx, u.name)
        self.assertEqual(kill.call_args.args[0], [])
        self.assertFalse(any(v == 'set-option' for v, _ in self.foreign.calls))

    def test_existing_in_place_unit_can_reparent(self):
        row = self.foreign_pane()
        u = adopt.adopt(self.ctx, 'default:' + row.pane_id)
        new = adopt.adopt(self.ctx, 'default:' + row.pane_id, name=u.name, role='orchestrator', mode='reparent')
        self.assertFalse(new.in_place)
        self.assertEqual(new.session_id, u.session_id)
        self.assertFalse(row.unit)

    def test_plain_shell_not_adoptable_and_unmanaged_peek(self):
        row = self.foreign.new_session('shell', ['/bin/sh'], cwd=self.cwd)
        row.server = 'default'
        self.assertFalse(others.other_rows(activity.Poll.take())[0]['adoptable']['in_place'])
        self.assertCode('not_adoptable', adopt.adopt, self.ctx, 'default:' + row.pane_id)
        self.foreign.screens[row.pane_id] = 'visible'
        self.assertEqual(units.peek(self.ctx, 'default:' + row.pane_id)['lines'], ['visible'])

    def test_read_archives_adopted_pane_when_original_process_is_gone(self):
        row = self.foreign_pane()
        u = adopt.adopt(self.ctx, 'default:' + row.pane_id)
        row.pane_pid += 100
        units.list_units()
        self.assertEqual(history.records()[0].session_id, u.session_id)
        self.assertEqual(state.get(u.name)['state'], 'stopped')
        self.assertEqual(len(others.other_rows(activity.Poll.take())), 1)

    def test_dry_run_adopt_and_release_preserve_source(self):
        row = self.foreign_pane()
        self.ctx.dry_run = True
        u = adopt.adopt(self.ctx, 'default:' + row.pane_id)
        self.assertIsNone(state.get(u.name))
        self.assertFalse(row.unit)
        self.ctx.dry_run = False
        u = adopt.adopt(self.ctx, 'default:' + row.pane_id)
        self.ctx.dry_run = True
        adopt.release(self.ctx, u.name)
        self.assertEqual(row.unit, u.name)
        self.assertIsNotNone(state.get(u.name))
