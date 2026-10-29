"""Concurrent TUI launches use only their own process trees, without native runtimes."""
import json
import os
import subprocess
import threading
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from unittest.mock import patch

from airship import store
from airship.core import activity, delivery, state, status, tick, units
from airship.framework.model import TickCheck
from airship.model import Observation, UnitSpec
from airship.runtimes.base import ToolCheck
from airship.runtimes.codex.adapter import Codex
from tests.fakes import FakeClock, FakeProcs
from tests.unit.test_units import UnitFixture


class TestSessionDiscovery(UnitFixture):
    def setUp(self):
        super().setUp()
        self.stack.enter_context(patch.dict(os.environ, {
            'HOME': self.tmp, 'CODEX_HOME': str(Path(self.tmp) / 'codex')}))
        self.rt = Codex()
        for name, value in [('check', ToolCheck(True, logged_in=True)), ('probe', {}), ('roster', [])]:
            self.stack.enter_context(patch.object(self.rt, name, return_value=value))
        self.processes = self.stack.enter_context(FakeProcs().installed())
        self.clock = self.stack.enter_context(FakeClock().installed())

    def test_concurrent_lanes_record_exact_sessions_in_tick_and_status(self):
        repo = Path(self.cwd)
        def git(*args):
            subprocess.run(['git', '-C', str(repo), *args], check=True, capture_output=True)
        git('init')
        git('-c', 'user.name=Test User', '-c', 'user.email=test@example.invalid',
            'commit', '--allow-empty', '-m', 'Initialize fixture')
        dirs = [Path(self.tmp) / ('tree-' + str(i)) for i in range(3)]
        for i, directory in enumerate(dirs):
            git('worktree', 'add', '-b', 'task-' + str(i), str(directory))
        alias = Path(self.tmp) / 'linked-tree'
        alias.symlink_to(dirs[1], target_is_directory=True)
        barrier = threading.Barrier(3)
        def launch(i):
            barrier.wait(timeout=10)
            return units.start(self.ctx, UnitSpec(name='task-' + str(i), runtime='codex', role='lane',
                                                 cwd=str(alias if i == 1 else dirs[i])))
        with ThreadPoolExecutor(max_workers=3) as pool:
            launched = list(pool.map(launch, range(3)))
        ids = [f'{i + 1:08x}-1111-4111-8111-111111111111' for i in range(3)]
        files = []
        for i, u in enumerate(launched):
            self.assertIsNone(state.get(u.name)['session_id'])
            self.processes.add(u.pane_pid, 1, ['/bin/sh'])
            self.processes.add(20000 + i, u.pane_pid, ['codex'])
            self.processes.add(30000 + i, 20000 + i, ['rollout-writer'])
            self.server.screens[u.pane_id] = '› '
            file = Path(os.environ['CODEX_HOME']) / 'sessions' / ('rollout-time-' + ids[i] + '.jsonl')
            files.append(file)
        # Creation order differs from launch order. The late writer creates an
        # empty file first; filling its header does not change directory mtimes.
        for i in (1, 2, 0):
            store.write_text(files[i], '' if i == 2 else json.dumps({
                'type': 'session_meta', 'payload': {'id': ids[i], 'cwd': str(dirs[i])}}) + '\n')
        # A sibling outside these pane trees uses the late lane's same cwd.
        # Directory/time matching alone would steal its valid rollout.
        sibling = files[2].with_name('rollout-time-ffffffff-1111-4111-8111-111111111111.jsonl')
        store.write_text(sibling, json.dumps({'type': 'session_meta', 'payload': {
            'id': 'ffffffff-1111-4111-8111-111111111111', 'cwd': str(dirs[2])}}) + '\n')
        self.processes.add(40000, 1, ['codex'], files=[str(sibling)])
        for i in range(2):
            self.processes.files[30000 + i] = [str(files[i])]
        tick.tick(self.ctx, fast=True, dry=True)
        self.assertTrue(all(state.get(u.name)['session_id'] is None for u in launched))
        tick.tick(self.ctx, fast=True)
        self.assertEqual([state.get(u.name)['session_id'] for u in launched], [*ids[:2], None])
        # Status persists activity cache; later ticks must retry its missing entry.
        status.host_status(self.ctx)
        # Retry well past startup.
        self.clock.advance(3600)
        tick.tick(self.ctx)
        self.assertIsNone(state.get(launched[2].name)['session_id'])
        self.processes.files[30002] = [str(files[2])]
        tick.tick(self.ctx, fast=True)
        self.assertIsNone(state.get(launched[2].name)['session_id'])
        store.write_text(files[2], json.dumps({'type': 'session_meta', 'payload': {
            'id': ids[2], 'cwd': str(dirs[2])}}) + '\n')
        tick.tick(self.ctx)
        self.assertEqual([state.get(u.name)['session_id'] for u in launched], ids)
        # Status uses the same guarded persistence path.
        state.update(launched[1].name, session_id=None)
        self.ctx.dry_run = True
        status.host_status(self.ctx)
        self.assertIsNone(state.get(launched[1].name)['session_id'])
        self.ctx.dry_run = False
        status.host_status(self.ctx)
        self.assertEqual([state.get(u.name)['session_id'] for u in launched], ids)

    def test_working_tui_reaches_status_and_blocks_delivery_and_tick_nudges(self):
        u = units.start(self.ctx, UnitSpec(name='worker', runtime='codex', role='lane', cwd=self.cwd))
        self.processes.add(u.pane_pid, 1, ['codex'])
        self.ctx.fw.ticks.checks = [TickCheck('idle', 'unused.py', applies_to='*')]
        sid = '11111111-1111-4111-8111-111111111111'
        path = Path(os.environ['CODEX_HOME']) / 'sessions' / ('rollout-time-' + sid + '.jsonl')
        for record in ({'type': 'session_meta', 'payload': {'id': sid, 'cwd': self.cwd}},
                       {'type': 'event_msg', 'payload': {'type': 'task_complete'}}):
            store.append_jsonl(path, record)
        fixtures = Path(__file__).resolve().parents[1] / 'fixtures/screens/codex/synthetic-v1'
        for known in (False, True):
            for name in ('busy--working', 'busy--working-tip', 'idle--working-completed'):
                with self.subTest(known=known, fixture=name):
                    state.update(u.name, session_id=sid if known else None)
                    self.processes.files[u.pane_pid] = [str(path)] if known else []
                    self.server.screens[u.pane_id] = (fixtures / (name + '.txt')).read_text()
                    busy = name.startswith('busy')
                    pv = activity.Poll.take().view(self.server.rows[u.pane_id])
                    self.assertEqual(delivery.ready(units.find(u.name), pv), 'busy' if busy else '')
                    data = status.host_status(self.ctx)
                    self.assertEqual(data['units'][0]['activity'], 'working' if busy else 'idle')
                    self.clock.advance(601)
                    with patch('airship.framework.exec.call', return_value={'actions': []}) as hook:
                        tick.tick(self.ctx)
                    self.assertEqual(hook.call_count, 0 if busy else 1)

    def test_stale_observation_cannot_overwrite_restarted_launch(self):
        state.update('sample', session_id=None, pane_pid=100, launch_id='first')
        st = state.get('sample')
        from airship.model import Unit
        u = Unit('sample', 'local')
        for changed in ({'launch_id': 'second'}, {'pane_pid': 101}, {'session_id': 'other'}):
            state.update('sample', **{k: v for k, v in st.items() if k != 'name'})
            state.update('sample', **changed)
            activity._record_session(u, st, Observation(session_id='observed'))
            current = state.get('sample')
            for key, value in changed.items():
                self.assertEqual(current[key], value)
            self.assertNotEqual(current['session_id'], 'observed')
