"""CLI-level regressions across services, using disposable homes and fake runtime processes."""
import argparse
import io
import json
import os
import queue
from pathlib import Path
import threading
import shlex
import unittest
from unittest import mock

from airship import config, errors, paths, runtimes, store, transport, util
from airship.cli import catalog
from airship.context import Ctx
from airship.core import hooks, models, permissions, state, units
from airship.framework.model import RoleDef
from airship.model import Capacity, Envelope, UnitSpec
from airship.moves import driver, facts, hostops, workspace
from airship.runtimes.base import ToolCheck
from airship.runtimes.claude.adapter import Claude
from airship.runtimes.claude import session as claude_session
from airship.runtimes.codex.adapter import Codex
from airship.runtimes.codex import session as codex_session
from tests.unit.test_inbox import InboxCase
from tests.unit.test_units import UnitFixture
from tests.unit.test_config_install_config import HomeTest
from tests.unit.test_runtimes_base import _RuntimeTest


class ReviewModels(InboxCase):
    def test_model_and_context_dry_runs_never_save_or_push_config(self):
        self.ctx.dry_run = True
        before = json.dumps(self.cfg.raw)
        with mock.patch.object(config, 'save') as saved, mock.patch.object(config, 'cmd_config_push') as pushed:
            models.cmd_models_use(self.ctx, argparse.Namespace(runtime='fake', model='stub-small', effort=None,
                                  role='agent', tier=None, host=None))
            models.cmd_models_ctx(self.ctx, argparse.Namespace(runtime='fake', limit='60%', host=None))
        saved.assert_not_called()
        pushed.assert_not_called()
        self.assertEqual(json.dumps(self.cfg.raw), before)
        self.assertFalse(paths.config_file().exists())

    def test_context_auto_restores_handoff_default(self):
        self.cfg.raw['context'] = {'claude': {'limit': 90000, 'limit_pct': 45}}
        self.cfg.raw['models'] = {'claude': {'default': {'model': 'stub-small'}}}
        with mock.patch.object(config, 'cmd_config_push'), mock.patch.object(runtimes, 'get', return_value=self.rt):
            models.cmd_models_ctx(self.ctx, argparse.Namespace(runtime='claude', limit='auto', host=None))
        self.assertEqual(config.resolved(config.load())['context']['claude'], {'limit': None, 'limit_pct': 70})
        with mock.patch.object(runtimes, 'get', return_value=self.rt):
            self.assertEqual(models.resolve(self.ctx, 'agent', 'claude', {})['ctx_limit'], 140000)

    def test_role_without_tier_and_null_model_inherit(self):
        self.fw.roles['custom'] = RoleDef(name='custom')
        self.cfg.raw['models'] = {'fake': {'agent': {'model': None}, 'default': {'model': 'stub-large'}}}
        result = models.resolve(self.ctx, 'agent', 'fake', {'framework_role': 'custom'})
        self.assertEqual(result['model'], 'stub-large')
        self.assertEqual(result['model_source'], 'config:models.fake.default.model')

    def test_idle_and_auth_hooks_record_idle_and_clear_dialog(self):
        for kind in ('idle_prompt', 'auth_success'):
            with self.subTest(kind=kind), mock.patch.dict(os.environ, {'AIRSHIP_UNIT': self.u.name}):
                state.update(self.u.name, state='waiting', blocked={'text': 'old'})
                hooks.handle('fake', 'Notification', {'session_id': 'sid', 'notification_type': kind})
                self.assertEqual(state.get(self.u.name)['state'], 'idle')
                self.assertIsNone(state.get(self.u.name)['blocked'])

    def test_destination_start_hook_marks_ready_without_releasing_move(self):
        state.lease(self.u.name, 'move-fixture', 'dest', 'verify')
        state.update(self.u.name, state='starting')
        with mock.patch.dict(os.environ, {'AIRSHIP_UNIT': self.u.name}):
            hooks.handle('fake', 'SessionStart', {'session_id': 'sid', 'source': 'resume'})
        current = state.get(self.u.name)
        self.assertEqual(current['state'], 'idle')
        self.assertEqual(current['source'], 'resume')
        self.assertEqual(current['move']['id'], 'move-fixture')

    def test_send_queue_cannot_mutate_a_moving_unit(self):
        from airship.core import delivery
        state.lease(self.u.name, 'move-fixture', 'source', 'freeze')
        for dry_run in (False, True):
            self.ctx.dry_run = dry_run
            self.assertError('unit_moving', delivery.send, self.ctx, self.u.name, 'text', queue=True)
            self.assertFalse(state.get(self.u.name).get('outbox'))

    def test_send_allows_native_hook_state_writes(self):
        from airship.core import delivery
        wrote = threading.Event()
        def native_send(*args):
            def hook():
                state.update(self.u.name, submitted_at=util.now_f())
                wrote.set()
            thread = threading.Thread(target=hook)
            thread.start()
            try:
                self.assertTrue(wrote.wait(1), "send held the hook's state lock")
            finally:
                thread.join(timeout=1)
        with mock.patch.object(self.rt, 'send', side_effect=native_send):
            self.assertEqual(delivery.send(self.ctx, self.u.name, "hello")['result'], 'sent')

    def test_permissions_use_schema_host_id(self):
        data = permissions.cmd_host_permissions(self.ctx, argparse.Namespace())
        self.assertEqual(data['hosts'][0]['id'], 'local')
        self.assertEqual(util.schema_errors(catalog.load_schema('host')['$defs']['data_host_permissions'], data), [])

    def test_outbox_yields_to_answers_arriving_during_flush(self):
        from airship.core import delivery
        state.update(self.u.name, outbox=[{'text': 'first'}, {'text': 'second'}])
        original = self.rt.send
        def answer_during_send(*args):
            original(*args)
            self.answered(question='Arrived during flush')
        with mock.patch.object(self.rt, 'send', side_effect=answer_during_send):
            self.assertEqual(delivery.flush_outbox(self.u.name), 1)
        self.assertEqual([text for _, text in self.server.sent], ['first'])
        self.assertEqual(state.get(self.u.name)['outbox'], [{'text': 'second'}])


class ReviewUnits(UnitFixture):
    def test_launch_script_restores_configured_path_after_login_shell(self):
        with mock.patch.dict(os.environ, {'PATH': '/fixture/runtime/bin:/usr/bin:/bin'}):
            u = self.launch()
        script = (paths.unit_dir(u.name) / 'launch.sh').read_text()
        self.assertIn('export PATH=/fixture/runtime/bin:/usr/bin:/bin', script)

    def test_blocked_hooks_disable_refresh_and_explain_reason(self):
        with mock.patch.object(self.rt, 'probe', return_value={'hooks_blocked': True}):
            u = self.launch(add_caps=['refresh'])
        self.assertFalse(state.get(u.name)['caps']['refresh'])
        self.assertIn('block session hooks', state.get(u.name)['caps_reason'])
        self.assertIn('hooks_unavailable', [w['code'] for w in self.ctx.warnings])

    def test_wait_accepts_string_duration(self):
        u = self.launch()
        result = units.cmd_wait(self.ctx, argparse.Namespace(target=u.name, until='idle', timeout='250ms'))
        self.assertTrue(result['met'])
        self.assertCode('invalid_value', units.cmd_wait, self.ctx,
                        argparse.Namespace(target=u.name, until='idle', timeout='bad'))

    def test_command_lanes_restart_on_move(self):
        args = argparse.Namespace(name='worker', argv=['--', 'sh', '-c', 'sleep 60'], host=None,
                                  cwd=self.cwd, worktree=False, base=None, tag=[], weight=None)
        units.cmd_lane_run(self.ctx, args)
        self.assertEqual(store.read_json(paths.unit_dir('worker') / 'spec.json')['on_move'], 'restart')

    def test_remote_command_global_flags_precede_passthrough(self):
        self.ctx.dry_run = True
        spec = UnitSpec(name='worker', role='lane', kind='command', argv=['sh', '-c', 'true'],
                        host='auto', cwd=self.cwd, on_move='restart')
        with mock.patch('airship.core.placement.place', return_value='peer'), \
             mock.patch.object(transport, 'call', return_value=Envelope(command='lane run', host='peer',
                               data={'unit': {'name': 'worker', 'host': 'peer'}})) as sent:
            units.start(self.ctx, spec)
        argv = sent.call_args.args[2]
        boundary = argv.index('--')
        self.assertLess(argv.index('--json'), boundary)
        self.assertLess(argv.index('--dry-run'), boundary)
        self.assertEqual(argv[boundary + 1:], ['sh', '-c', 'true'])

    def test_resumed_unit_runs_in_allowed_direnv(self):
        envrc = Path(self.cwd) / '.envrc'
        envrc.write_text('export FIXTURE_ENV=1\n')
        record = {'id': 'm-fixture', 'name': 'worker', 'cwd': self.cwd,
                  'spec': UnitSpec(name='worker', runtime='fake', cwd=self.cwd).to_json(),
                  'manifest': {'deps': [{'id': 'direnv-allow', 'envrc_sha256': util.sha256_file(envrc)}]}}
        with mock.patch.object(hostops.shutil, 'which', return_value='/fixture/bin/direnv'):
            u = hostops._start(self.ctx, record)
        script = (paths.unit_dir(u.name) / 'launch.sh').read_text()
        self.assertIn(shlex.join(['direnv', 'exec', str(Path(self.cwd).resolve()), 'fake-agent']), script)

    def test_source_rollback_accepts_creation_timestamp(self):
        spec = {**UnitSpec(name='worker', runtime='fake', cwd=self.cwd).to_json(),
                'owns_worktree': True, 'session_id': 'sid'}
        record = {'id': 'm-fixture', 'name': 'worker', 'cwd': self.cwd, 'created': util.now(),
                  'source': 'local', 'to': 'peer', 'spec': spec}
        restored = hostops._start(self.ctx, record, rollback=True)
        self.assertEqual(restored.session_id, 'sid')
        self.assertTrue(state.get('worker')['owns_worktree'])

    def test_watch_forwards_refresh_to_remote_control_stream(self):
        from airship.core import status
        self.ctx.stdin = io.BytesIO(b'refresh\n')
        events = []
        self.ctx.emit = events.append
        controls = {'peer': queue.Queue()}
        with mock.patch.object(status, 'status', return_value={'hosts': []}), \
             mock.patch.object(status.select, 'select', return_value=([self.ctx.stdin], [], [])), \
             mock.patch.object(util, 'sleep', side_effect=KeyboardInterrupt):
            with self.assertRaises(KeyboardInterrupt):
                status._watch_loop(self.ctx, [], 2, queue.Queue(), {'peer': {'id': 'peer', 'reachable': True}}, controls)
        self.assertEqual(controls['peer'].get_nowait(), 'refresh\n')
        self.assertEqual([e['type'] for e in events], ['host', 'host'])

    def test_early_source_facts_retain_the_source_version(self):
        from airship import VERSION
        from airship.core.activity import Poll
        self.ctx._airship_poll = Poll(procs=[], rows=[])
        self.assertEqual(facts.source_facts(self.ctx, 'missing', {})['version'], VERSION)
        self.launch()
        state.update('worker', cwd=self.tmp, dir=self.tmp)
        with mock.patch.object(facts.workspace, 'classify', return_value='dir'), \
             mock.patch.object(facts.workspace, '_toplevel', return_value=None):
            result = facts.source_facts(self.ctx, 'worker', {})
        self.assertIn('invalid', result['ws'])
        self.assertEqual(result['version'], VERSION)

    def test_destination_preflight_without_source_session_id(self):
        with mock.patch.object(facts.placement, 'capacity', return_value=Capacity(mem_free_pct=80)), \
             mock.patch.object(facts.platform, 'disk_free_gb', return_value=100), \
             mock.patch.object(facts.platform, 'case_insensitive', return_value=False), \
             mock.patch.object(facts, '_tools', return_value={}):
            result = facts.dest_facts(self.ctx, {'name': 'worker', 'runtime': 'fake', 'cwd': self.cwd}, {})
        self.assertEqual(result['session']['strategy'], 'fresh')


class ReviewMovePayloads(unittest.TestCase):
    def test_large_move_payload_is_stdin_only(self):
        payload = {'spec': {'text': 'x' * 300000}}
        ctx = Ctx(cfg=config.Config(), host_id='local')
        with mock.patch.object(transport, 'call', return_value=Envelope(command='_move reserve', host='peer', data={})) as sent:
            driver._call(ctx, 'peer', 'reserve', 'm-fixture', payload)
        self.assertEqual(sent.call_args.args[2], ['_move', 'reserve', 'm-fixture', '-'])
        self.assertEqual(json.loads(sent.call_args.kwargs['input']), payload)
        ctx.stdin = io.BytesIO(json.dumps(payload).encode())
        with mock.patch.object(hostops, 'run_op', return_value={}) as operated:
            hostops.cmd__move(ctx, argparse.Namespace(op='reserve', id='m-fixture', rest=['-']))
        self.assertEqual(operated.call_args.args[-1], payload)

    def test_paths_reject_trailing_newlines(self):
        for fn, value in ((paths.unit_dir, 'worker'), (paths.unit_state, 'worker'),
                          (paths.decision_file, 'd-123456abcdef'), (paths.history_file, 'h-123456abcdef')):
            with self.subTest(fn=fn.__name__), self.assertRaises(errors.AirshipError):
                fn(value + '\n')
        with self.assertRaises(errors.AirshipError):
            paths.move_file('mv-123456abcdef\n', '')

    def test_file_observation_avoids_network_name_resolution(self):
        from airship.host import procs
        with mock.patch.object(util, 'run', return_value=util.Proc(0, '', '')) as observed:
            procs._lsof(['-d', 'cwd'], [810001])
        self.assertIn('-nP', observed.call_args.args[0])

    def test_watch_spec_uses_only_protocol_event_names(self):
        text = (Path(__file__).resolve().parents[2] / 'docs/spec/cli.md').read_text()
        read_section = text.split('### 6.5 Read')[1].split('### 6.6')[0]
        self.assertNotIn('one `status` event', read_section)
        for name in ('host', 'host_beat', 'host_error'):
            self.assertIn('`' + name + '`', read_section)


class ReviewRuntimeRollback(_RuntimeTest):
    def test_abort_removes_imported_transcript_and_its_install_record(self):
        sid = 'aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee'
        relative = 'rollout-time-' + sid + '.jsonl'
        bundle = self.root / 'bundle'
        store.write_text(bundle / relative, json.dumps({'type': 'session_meta', 'payload': {'id': sid}}) + '\n')
        created = Codex().import_session({'id': sid, 'files': [{'path': relative}]}, str(bundle), str(self.root))
        target = codex_session._root() / 'sessions' / relative
        self.assertTrue(target.exists())
        self.assertTrue(store.read_json(paths.install_file())['outside'])
        workspace.abort(None, {'id': 'm-fixture', 'created': created})
        self.assertFalse(target.exists())
        self.assertFalse(store.read_json(paths.install_file())['outside'])

    def test_codex_abort_removes_only_imported_index_row(self):
        rt = Codex()
        index = codex_session._root() / 'session_index.jsonl'
        existing = {'id': 'other', 'thread_name': 'keep'}
        store.append_jsonl(index, existing)
        row = {'id': 'carried', 'thread_name': 'moved'}
        created = rt.import_session({'id': 'carried', 'files': [], 'index_line': row}, str(self.root), str(self.root))
        later = {'id': 'later', 'thread_name': 'keep too'}
        store.append_jsonl(index, later)
        store.append_jsonl(index, {'id': 'carried', 'thread_name': 'resume updated index'})
        rec = {'id': 'm-fixture', 'created': created}
        workspace.abort(None, rec)
        workspace.abort(None, rec)
        self.assertEqual([json.loads(line) for line in index.read_text().splitlines()], [existing, later])
        self.assertFalse(store.read_json(paths.install_file())['outside'])

    def test_codex_abort_removes_new_index_and_preserves_preexisting_row(self):
        rt = Codex()
        index = codex_session._root() / 'session_index.jsonl'
        blob = {'id': 'carried', 'files': [], 'index_line': {'id': 'carried'}}
        first = rt.import_session(blob, str(self.root), str(self.root))
        self.assertTrue(first)
        self.assertEqual(rt.import_session(blob, str(self.root), str(self.root)), [])
        workspace.abort(None, {'id': 'm-fixture', 'created': first})
        self.assertFalse(index.exists())

    def test_claude_abort_restores_exact_trust_file_and_keeps_other_changes(self):
        rt = Claude()
        trust_file = Path(str(claude_session._root()) + '.json')
        before = '{"projects": {"/fixture/other": {"hasTrustDialogAccepted": true}}, "theme": "keep"}\n'
        for concurrent in (False, True):
            with self.subTest(concurrent=concurrent):
                store.write_text(trust_file, before)
                created = rt.import_session({'files': []}, str(self.root), str(self.root))
                if concurrent:
                    store.update_json(trust_file, lambda doc: doc.update(other='preserve'))
                workspace.abort(None, {'id': 'm-fixture', 'created': created})
                if concurrent:
                    data = store.read_json(trust_file)
                    self.assertEqual(data['other'], 'preserve')
                    self.assertNotIn(str(self.root), data['projects'])
                else:
                    self.assertEqual(trust_file.read_text(), before)

    def test_claude_abort_removes_new_trust_file(self):
        created = Claude().import_session({'files': []}, str(self.root), str(self.root))
        trust_file = Path(str(claude_session._root()) + '.json')
        self.assertTrue(trust_file.exists())
        workspace.abort(None, {'id': 'm-fixture', 'created': created})
        self.assertFalse(trust_file.exists())

    def test_runtime_detection_handles_interpreter_wrappers(self):
        from airship.runtimes.stub.adapter import Stub
        for runtime in (Claude(), Codex(), Stub()):
            with self.subTest(runtime=runtime.name):
                argv = ["/fixture/Python", "/fixture/bin/" + runtime.name] if runtime.name != "stub" else ["/fixture/Python", "/fixture/airship.pyz", "_stub-tui"]
                self.assertTrue(runtime.detect(shlex.join(argv)))
                self.assertFalse(runtime.detect('/fixture/Python /fixture/unrelated.py ' + runtime.name))

    def test_managed_hook_policy_is_rechecked_after_cached_probe(self):
        rt = Claude()
        with mock.patch.object(rt, 'check') as checked:
            checked.return_value.version = 'fixture'
            self.assertFalse(rt.probe()['hooks_blocked'])
            store.write_json(claude_session._root() / 'managed-settings.json', {'allowManagedHooksOnly': True})
            self.assertTrue(rt.probe()['hooks_blocked'])

    def test_doctor_reports_blocked_hooks_and_remedy(self):
        from airship.install import doctor
        runtime = Claude()
        store.write_json(claude_session._root() / 'managed-settings.json', {'allowManagedHooksOnly': True})
        ctx = Ctx(cfg=config.Config(), host_id='local')
        with mock.patch.object(runtimes, 'names', return_value=['claude']), \
             mock.patch.object(runtimes, 'get', return_value=runtime), \
             mock.patch.object(runtime, 'check', return_value=ToolCheck(True, '/fixture/runtime', '1', logged_in=True)), \
             mock.patch('airship.host.tmux.version', return_value=(3, 5)), \
             mock.patch('airship.host.scheduler.status', return_value={'backend': 'none', 'installed': False}):
            report = doctor.doctor(ctx)
        row = next(c for c in report.checks if c.id == 'claude_hooks_blocked')
        self.assertEqual(row.level, 'fail')
        self.assertIn('administrator', row.remedy)

    def test_emulated_codex_confirms_submission_within_the_same_second(self):
        import time
        from airship.runtimes.stub.tui import _TUI
        tui = _TUI(['--emulate', 'codex'])
        self.addCleanup(tui._close)
        before = time.time()
        with mock.patch.object(tui, '_hook'), mock.patch.object(tui, '_draw'):
            tui._turn('@dialog permission')
        server = mock.Mock()
        server.capture.return_value = 'Allow?\n❯ 1. Yes, proceed\n  2. No, cancel\nEsc to cancel'
        self.assertTrue(Codex().submitted(server, '%1', {'transcript': str(tui.path)}, before))

    def test_stop_hook_continuation_records_answer_receipt_once(self):
        from airship.runtimes.stub.tui import _TUI
        tui = _TUI([])
        answer = '[answer d-123456abcdef] Q: Proceed? — A: exact answer'
        second = answer.replace('d-123456abcdef', 'd-abcdef123456')
        pending = iter([answer, second, None])
        def hook(event, **kw):
            text = next(pending) if event == 'Stop' else None
            return {'decision': 'block', 'reason': text} if text else None
        with mock.patch.object(tui, '_hook', side_effect=hook), mock.patch.object(tui, '_draw'):
            tui._turn('@reply ready')
        receipts = [json.loads(line)['text'] for line in (tui.directory / 'stub-received.jsonl').read_text().splitlines()]
        self.assertEqual(receipts, ['@reply ready', answer, second])


class ReviewDeploy(HomeTest):
    def test_deploy_continues_when_framework_is_deleted(self):
        import sys
        from airship.install import hosts
        missing = errors.AirshipError('framework', 'framework is missing', code='framework_missing')
        with mock.patch.object(hosts, '_archive', return_value=b'fixture'), \
             mock.patch.object(hosts, '_bootstrap', return_value=json.dumps(sys.executable).encode()), \
             mock.patch.object(config, '_push', return_value={'pushed': ['box-a'], 'stale': []}), \
             mock.patch('airship.framework.loader.sync', side_effect=missing), \
             mock.patch.object(transport, 'call', return_value=Envelope(command='init', host='box-a', data={})) as initialized:
            result = hosts.deploy(self.ctx, 'box-a')
        self.assertTrue(result['ok'])
        self.assertIsNone(result['framework_digest'])
        self.assertIn('framework_missing', [w['code'] for w in self.ctx.warnings])
        self.assertEqual(initialized.call_args.args[2], ['init', '--host-mode', '--no-scheduler'])
