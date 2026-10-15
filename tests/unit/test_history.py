import argparse
from unittest.mock import patch

from airship import paths, store, util
from airship.core import units, history, state
from tests.unit.test_units import UnitFixture


class TestHistory(UnitFixture):
    def test_archive_idempotent_and_order_filters(self):
        u = self.launch()
        with patch('airship.util.now', return_value=100):
            first = history.archive(u)
        with patch('airship.util.now', return_value=200):
            again = history.archive(u)
            v = self.launch('second')
            newer = history.archive(v)
        self.assertEqual(first, again)
        self.assertEqual(history.records(), [newer, first])
        self.assertEqual(history.records(name=u.name), [first])
        self.assertEqual(history.records(limit=1), [newer])
        self.assertEqual(history.records(limit=0), [])
        self.assertEqual(first.session_id, u.session_id)

    def test_corrupt_records_skipped_and_not_found_errors(self):
        store.write_json(paths.history_dir() / 'h-0123456789ab.json', {'id': 'wrong'})
        self.assertEqual(history.records(), [])
        self.assertCode('history_not_found', history.get, 'h-0123456789ab')
        self.assertCode('invalid_value', history.records, -1)

    def test_history_resume_clears_original_prompt_and_uses_current_policy(self):
        u = self.launch(prompt='Do once')
        record = history.close(u)
        self.host.permissions = {'mode': 'unattended'}
        v = history.resume(self.ctx, record.id, as_name='resumed')
        self.assertEqual(v.session_id, u.session_id)
        self.assertEqual(v.name, 'resumed')
        self.assertEqual(self.rt.launched[-1].permission, 'unattended')
        self.assertIsNone(self.rt.launched[-1].prompt)
        history.forget(record.id)
        self.assertCode('history_not_found', history.get, record.id)

    def test_archive_is_written_before_kill_failure(self):
        u = self.launch()
        with patch.object(self.server, 'kill_session', side_effect=RuntimeError('kill failed')):
            with self.assertRaises(RuntimeError):
                history.close(u)
        self.assertEqual(history.records()[0].session_id, u.session_id)
        self.assertIsNotNone(state.get(u.name))

    def test_sweep_grace_and_never_sweeps_lease_or_restart_capability(self):
        lane = self.launch(role='lane')
        permanent = self.launch('coordinator', role='orchestrator')
        for u in (lane, permanent):
            self.server.rows[u.pane_id].pane_dead = True
        with patch('airship.util.now', return_value=100):
            self.assertEqual(history.sweep([lane, permanent]), [])
        with patch('airship.util.now', return_value=159):
            self.assertEqual(history.sweep([lane, permanent]), [])
        state.lease(lane.name, 'move-token', 'source', 'fenced')
        with patch('airship.util.now', return_value=200):
            self.assertEqual(history.sweep([lane, permanent]), [])
            state.release_lease(lane.name)
            self.assertEqual(history.sweep([lane, permanent]), [lane.name])
        self.assertIsNotNone(state.get(permanent.name))

    def test_reap_dry_run_has_no_state_writes(self):
        u = self.launch(role='lane')
        self.server.rows[u.pane_id].pane_dead = True
        self.ctx.dry_run = True
        before = state.get(u.name)
        result = history.cmd_reap(self.ctx, argparse.Namespace(role=None))
        self.assertEqual(result['reaped'], [u.id])
        self.assertEqual(state.get(u.name), before)
        self.assertEqual(history.records(), [])

    def test_runner_archive_resumes_without_interactive_session_id(self):
        u = self.launch(kind='runner', run='/tmp/fake-runner.py', role='lane')
        state.update(u.name, session_id=None)
        u.session_id = None
        record = history.close(u)
        self.assertTrue(record.resumable)
        self.assertEqual(history.resume(self.ctx, record.id).kind, 'runner')
