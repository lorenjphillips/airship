import argparse
from unittest.mock import patch

from airship import paths, store, errors, util
from airship.cli import catalog
from airship.model import Activity, Observation, Envelope, HostConfig
from airship.core import units, activity, status, state
from tests.unit.test_units import UnitFixture


class TestStatus(UnitFixture):
    def test_complete_host_schema_and_one_poll(self):
        u = self.launch()
        self.foreign_pane()
        for i in range(60):
            store.append_jsonl(paths.events_file(), {'seq': i, 'ts': i, 'type': 'move'})
        with patch.object(activity.Poll, 'take', wraps=activity.Poll.take) as take:
            result = status.host_status(self.ctx)
        self.assertEqual(take.call_count, 1)
        self.assertEqual(len(result['units']), 1)
        self.assertEqual(len(result['other']), 1)
        self.assertEqual(len(result['events']), 50)
        self.assertEqual(util.schema_errors(catalog.load_schema('status'), {'hosts': [result]}), [])
        self.assertEqual(util.schema_errors(catalog.load_schema('unit'), result['units'][0]), [])

    def test_brief_does_not_capture_any_screens(self):
        self.launch()
        self.foreign_pane()
        self.server.calls.clear()
        self.foreign.calls.clear()
        result = status.host_status(self.ctx, brief=True)
        self.assertEqual(set(result), {'id', 'label', 'reachable', 'version', 'metrics', 'capacity', 'permissions'})
        for srv in (self.server, self.foreign):
            self.assertFalse(any(v == 'capture-pane' for v, _ in srv.calls))

    def test_unit_optional_fields_and_move_overlay(self):
        u = self.launch()
        state.update(u.name, model_source='explicit', ctx_window=200000, moved_from='box-a',
                     pending={'model': 'stub-large', 'apply': 'idle'}, framework_status={'chips': [], 'data': {'count': 3}})
        with patch('airship.moves.api.unit_move_fields', return_value={'move': {'id': 'move-token'}}):
            result = status.unit_json(u, Activity('working', 'tests', 3), Observation(ctx_tokens=1234))
        self.assertEqual(result['ctx_tokens'], 1234)
        self.assertEqual(result['framework']['data']['count'], 3)
        self.assertEqual(result['move']['id'], 'move-token')
        for name in ('blocked', 'pending', 'refresh', 'permissions', 'caps_reason', 'moved_at', 'move_notes', 'ctx_limit_source'):
            self.assertIn(name, result)

    def test_worktree_ownership_is_explicit_for_clients(self):
        u = self.launch()
        self.assertFalse(status.unit_json(u, Activity('idle'), Observation())['owns_worktree'])
        state.update(u.name, owns_worktree=True)
        result = status.unit_json(u, Activity('idle'), Observation())
        self.assertTrue(result['owns_worktree'])
        self.assertEqual(util.schema_errors(catalog.load_schema('unit'), result), [])

    def test_status_unreachable_preserves_cached_fields(self):
        h = HostConfig('box-a', label='Box A')
        store.write_json(paths.state_dir() / 'status-cache.json', {'box-a': {'id': 'box-a', 'ts': 10, 'units': [{'name': 'old'}]}})
        with patch('airship.inventory.get', return_value=h), patch('airship.transport.call', side_effect=errors.unreachable('offline')):
            result = status.status(self.ctx, ['box-a'])
        row = result['hosts'][0]
        self.assertFalse(row['reachable'])
        self.assertEqual(row['units'], [{'name': 'old'}])
        self.assertGreater(row['stale_s'], 0)

    def test_app_seen_and_cached_framework_status(self):
        self.ctx.client = 'app'
        store.write_json(paths.state_dir() / 'framework' / 'status.json', {'ts': util.now(), 'result': {'chips': [{'text': 'healthy', 'tone': 'ok'}], 'data': {}}})
        result = status.host_status(self.ctx)
        self.assertEqual(result['framework']['chips'][0]['text'], 'healthy')
        self.assertIsNotNone(store.read_json(paths.state_dir() / 'app_seen.json')['ts'])

    def test_ls_filters_parent_role_dead(self):
        live = self.launch('live', role='lane', parent='coordinator')
        dead = self.launch('dead', role='lane', parent='coordinator')
        self.launch('other', parent='coordinator')
        self.server.rows[dead.pane_id].pane_dead = True
        result = status.cmd_ls(self.ctx, argparse.Namespace(host=None, role='lane', parent='coordinator', dead=True, other=False))
        self.assertEqual([u['name'] for u in result['units']], ['dead'])
        self.assertEqual(result['other'], [])

    def test_watch_emits_status_events_at_interval(self):
        events = []
        self.ctx.emit = events.append
        with patch('airship.util.sleep', side_effect=KeyboardInterrupt):
            with self.assertRaises(KeyboardInterrupt):
                status.watch(self.ctx, ['local'], 2)
        self.assertEqual(events[0]['type'], 'host')
        self.assertEqual(events[0]['host'], 'local')
        self.assertEqual(events[0]['data']['id'], 'local')
        self.assertCode('invalid_value', status.watch, self.ctx, ['local'], 1)

    def test_nested_framework_collect_output_and_background_refresh_dedup(self):
        from airship.framework.model import StatusHook
        u = self.launch()
        self.ctx.fw.status = StatusHook(exec='/tmp/fake-status.py', ttl_s=10)
        store.write_json(paths.state_dir() / 'framework' / 'status.json', {'ts': 1, 'result': {
            'host': {'chips': [{'text': 'host chip', 'tone': 'ok'}], 'data': {}},
            'units': {u.name: {'chips': [{'text': 'unit chip', 'tone': 'info'}], 'data': {}}}}})
        with patch('airship.util.spawn_detached', return_value=1) as spawn:
            result = status.host_status(self.ctx)
            status.host_status(self.ctx)
        self.assertEqual(spawn.call_count, 1)
        self.assertEqual(result['framework']['chips'][0]['text'], 'host chip')
        self.assertEqual(result['units'][0]['framework']['chips'][0]['text'], 'unit chip')

    def test_blocked_notification_clears_when_dialog_disappears(self):
        u = self.launch()
        self.server.screens[u.pane_id] = 'Do you want to proceed?'
        status.host_status(self.ctx)
        status.host_status(self.ctx)
        self.assertEqual(len(store.read_jsonl(paths.events_file())), 1)
        self.server.screens[u.pane_id] = '>'
        status.host_status(self.ctx)
        self.server.screens[u.pane_id] = 'Do you want to proceed?'
        status.host_status(self.ctx)
        self.assertEqual(len(store.read_jsonl(paths.events_file())), 2)
