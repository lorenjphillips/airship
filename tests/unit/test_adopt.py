import shlex
from contextlib import ExitStack
from pathlib import Path
from unittest.mock import patch

from airship import paths, store, errors
from airship.core import adopt, activity, units, history, state, others, tick, status
from airship.cli import catalog
from airship.framework.model import TierLevel
from airship import util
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
        observed = self.rt.observe(activity.Poll.take().view(row), {}, {})
        self.assertEqual(state.get(u.name)['transcript'], observed.transcript)
        self.assertEqual([v for v, _ in self.foreign.calls if v not in ('capture-pane',)], ['set-option'])
        self.assertEqual(others.other_rows(activity.Poll.take()), [])
        result = adopt.release(self.ctx, u.name)
        self.assertEqual(result['pane'], row.pane_id)
        self.assertIsNotNone(self.foreign.pane(row.pane_id))
        self.assertEqual(len(others.other_rows(activity.Poll.take())), 1)

    def test_absent_settings_stay_unknown_through_reparent_and_restart(self):
        self.cfg.raw['models'] = {'fake': {'default': {'model': 'stub-large', 'effort': 'medium'}}}
        self.ctx.fw.tiers.default = 'custom'
        self.ctx.fw.tiers.levels['custom'] = TierLevel(name='custom', model={'fake': 'stub-small'}, effort={'fake': 'high'})
        row = self.foreign_pane()
        u = adopt.adopt(self.ctx, 'default:' + row.pane_id)
        data = status.unit_json(u, *units._snapshot(u.name)[2:])
        self.assertIsNone(data['effort'])
        self.assertIsNone(data['model'])
        self.assertEqual(util.schema_errors(catalog.load_schema('unit'), data), [])
        spec = store.read_json(paths.unit_dir(u.name) / 'spec.json')
        self.assertIsNone(spec['effort'])
        self.assertIsNone(spec['model'])
        u = adopt.adopt(self.ctx, 'default:' + row.pane_id, name=u.name, mode='reparent')
        for restart in (False, True):
            if restart:
                units.restart(self.ctx, u.name)
            script = (paths.unit_dir(u.name) / 'launch.sh').read_text()
            argv = shlex.split(next(line for line in script.splitlines() if line.startswith('fake-agent ')))
            self.assertNotIn('--effort', argv)
            self.assertNotIn('--model', argv)
            self.assertIsNone(state.get(u.name)['effort'])
            self.assertIsNone(state.get(u.name)['model'])

    def test_reparent_preserves_each_absent_flag_independently(self):
        self.cfg.raw['models'] = {'fake': {'default': {'model': 'stub-large', 'effort': 'medium'}}}
        for flags, expected in ((['--model', 'stub-small'], ('stub-small', None)),
                                (['--effort', 'high'], (None, 'high'))):
            with self.subTest(flags=flags):
                row = self.foreign_pane(session='partial-' + flags[0][2:])
                self.table[-1]['argv'] += flags
                u = adopt.adopt(self.ctx, 'default:' + row.pane_id, mode='reparent')
                self.assertEqual((u.model, u.effort), expected)
                script = (paths.unit_dir(u.name) / 'launch.sh').read_text()
                argv = shlex.split(next(line for line in script.splitlines() if line.startswith('fake-agent ')))
                self.assertEqual('--effort' in argv, expected[1] is not None)
                self.assertEqual('--model' in argv, expected[0] is not None)

    def test_real_runtime_reparent_argv_preserves_each_runtime_default(self):
        from airship.runtimes.claude.adapter import Claude
        from airship.runtimes.codex.adapter import Codex
        self.host.slots = 100
        for runtime_type in (Claude, Codex):
            adapter = runtime_type()
            runtime = adapter.name
            self.cfg.raw['models'] = {runtime: {
                'default': {'model': 'stub-large', 'effort': 'medium'},
                'orchestrator': {'model': 'stub-large', 'effort': 'high'}}}
            self.ctx.fw.tiers.default = 'custom'
            self.ctx.fw.tiers.levels['custom'] = TierLevel(
                name='custom', model={runtime: 'stub-large'}, effort={runtime: 'high'})
            with ExitStack() as stack:
                stack.enter_context(patch('airship.runtimes.get', return_value=adapter))
                stack.enter_context(patch('airship.runtimes.detect',
                                         side_effect=lambda argv: runtime if runtime in argv else None))
                for method in ('check', 'roster', 'context_window', 'observed_window', 'efforts',
                               'observe', 'blocked', 'ready_for_input', 'idle_reason'):
                    stack.enter_context(patch.object(adapter, method, side_effect=getattr(self.rt, method)))
                stack.enter_context(patch.object(adapter, 'session_id', return_value='known-session'))
                stack.enter_context(patch.object(adapter, 'probe', return_value={}))
                # Native argv/settings construction is real; discovery and trust writes are fake.
                stack.enter_context(patch.object(adapter, '_trust_folder', create=True))
                if runtime == 'codex':
                    stack.enter_context(patch.object(adapter, '_model', return_value=None))
                for in_place in (False, True):
                    for present in (None, 'model', 'effort'):
                        with self.subTest(runtime=runtime, in_place=in_place, present=present):
                            name = f'{runtime}-{in_place}-{present}'
                            row = self.foreign_pane(session=name)
                            original = [runtime]
                            if present == 'model':
                                original += ['--model', 'stub-small']
                            if present == 'effort':
                                original += (['--effort', 'high'] if runtime == 'claude' else
                                             ['-c', 'model_reasoning_effort="high"'])
                            self.table[-1]['argv'] = original
                            if in_place:
                                adopt.adopt(self.ctx, 'default:' + row.pane_id, name=name)
                            u = adopt.adopt(self.ctx, 'default:' + row.pane_id, name=name,
                                            role='orchestrator', mode='reparent')
                            script = (paths.unit_dir(name) / 'launch.sh').read_text()
                            argv = shlex.split(next(line for line in script.splitlines()
                                                    if line.startswith(runtime + ' ')))
                            observed = adapter.parse_observed(argv)
                            expected_model = 'stub-small' if present == 'model' else None
                            expected_effort = 'high' if present == 'effort' else None
                            self.assertEqual(observed.get('model'), expected_model)
                            self.assertEqual(observed.get('effort'), expected_effort)
                            self.assertEqual(any(arg in ('--model', '-m') for arg in argv), present == 'model')
                            self.assertEqual(any(arg == '--effort' or arg.startswith('model_reasoning_effort=')
                                                 for arg in argv), present == 'effort')
                            from airship.model import Activity, Observation
                            data = status.unit_json(u, Activity(), Observation(session_id=u.session_id))
                            self.assertEqual(data['model'], expected_model)
                            self.assertEqual(data['effort'], expected_effort)
                            if present != 'model':
                                self.assertEqual(data['model_source'], 'runtime default')
                            saved = history.records(name=name)[0].spec
                            self.assertEqual(saved['settings']['preserve_runtime_defaults'],
                                             [key for key in ('model', 'effort') if key != present])

    def test_invalid_reparent_launch_leaves_source_and_adopted_state_untouched(self):
        from airship.framework.model import BriefSection, Provenance
        for in_place in (False, True):
            for failure in ('template', 'settings', 'argv'):
                with self.subTest(in_place=in_place, failure=failure), ExitStack() as stack:
                    name = f'source-{in_place}-{failure}'
                    row = self.foreign_pane(session=name)
                    if in_place:
                        adopt.adopt(self.ctx, 'default:' + row.pane_id, name=name)
                    before = state.get(name)
                    spec_path = paths.unit_dir(name) / 'spec.json'
                    before_spec = spec_path.read_bytes() if spec_path.exists() else None
                    records = history.records()
                    if failure == 'template':
                        template = Path(self.tmp) / 'invalid.md'
                        template.write_text('{{unknown_launch_variable}}')
                        stack.enter_context(patch.object(self.ctx.fw, 'brief', [BriefSection(
                            id='invalid', file='invalid.md', provenance=Provenance(base_dir=self.tmp))]))
                    else:
                        method = 'hook_settings' if failure == 'settings' else 'resume'
                        stack.enter_context(patch.object(self.rt, method, side_effect=errors.usage('invalid launch')))
                    kill = stack.enter_context(patch('airship.host.procs.kill_pids', return_value=[]))
                    with self.assertRaises(errors.AirshipError) as caught:
                        adopt.adopt(self.ctx, 'default:' + row.pane_id, name=name,
                                    role='orchestrator', mode='reparent')
                    if failure == 'template':
                        self.assertEqual(caught.exception.code, 'framework_invalid')
                        self.assertIn('unknown_launch_variable', str(caught.exception))
                        self.assertIn('framework validate', caught.exception.hint)
                    kill.assert_not_called()
                    self.assertEqual(state.get(name), before)
                    self.assertEqual(history.records(), records)
                    self.assertEqual(spec_path.read_bytes() if spec_path.exists() else None, before_spec)
                    self.assertIs(self.foreign.pane(row.pane_id), row)
                    self.assertFalse(self.server.has_session(name))
                    self.assertEqual(row.unit, name if in_place else None)

    def test_reparent_rechecks_readiness_after_building_launch(self):
        row = self.foreign_pane()
        original = self.rt.resume
        def prepared(spec):
            plan = original(spec)
            self.foreign.screens[row.pane_id] = 'esc to interrupt'
            return plan
        with patch.object(self.rt, 'resume', side_effect=prepared), \
             patch('airship.host.procs.kill_pids', return_value=[]) as kill:
            self.assertCode('busy', adopt.adopt, self.ctx, 'default:' + row.pane_id, mode='reparent')
        kill.assert_not_called()
        self.assertEqual(history.records(), [])
        self.assertIsNone(state.get(row.session))
        self.assertFalse(row.unit)

    def test_explicit_later_effort_overrides_preserved_default(self):
        row = self.foreign_pane()
        self.cfg.raw['models'] = {'fake': {'default': {'model': 'stub-large', 'effort': 'medium'}}}
        u = adopt.adopt(self.ctx, 'default:' + row.pane_id, mode='reparent')
        state.update(u.name, pending={'effort': 'high'})
        units.restart(self.ctx, u.name)
        self.assertEqual(self.rt.launched[-1].effort, 'high')
        self.assertIsNone(self.rt.launched[-1].model)

    def test_explicit_observed_settings_survive_reparent(self):
        row = self.foreign_pane()
        self.table[-1]['argv'] += ['--model', 'stub-small', '--effort', 'high']
        self.cfg.raw['models'] = {'fake': {'default': {'model': 'stub-large', 'effort': 'medium'}}}
        u = adopt.adopt(self.ctx, 'default:' + row.pane_id, mode='reparent')
        self.assertEqual((u.model, u.effort), ('stub-small', 'high'))
        units.restart(self.ctx, u.name)
        self.assertEqual((self.rt.launched[-1].model, self.rt.launched[-1].effort), ('stub-small', 'high'))

    # ASSUMED(Shell printer/loop evidence warrants a warning, without proving supervision.)
    def test_reparent_source_warnings(self):
        row = self.foreign_pane()
        self.foreign.set_window_opts(row.target, {'remain-on-exit': 'on'})
        self.table[0]['argv'] = ['/bin/sh', '-c', 'while true; do fake-agent; echo "session exited"; done']
        with patch('airship.runtimes.detect', side_effect=lambda argv: 'fake' if shlex.split(argv)[0] == 'fake-agent' else None):
            adopt.adopt(self.ctx, 'default:' + row.pane_id, mode='reparent')
        warnings = {w['code']: w for w in self.ctx.warnings}
        self.assertIn('adoption_remain_on_exit', warnings)
        self.assertIn('adoption_wrapper', warnings)
        for warning in warnings.values():
            self.assertIn('disable', warning['hint'])
            self.assertIn('one live copy', warning['hint'])
        self.assertEqual(self.foreign.window_opts[row.target]['remain-on-exit'], 'on')

    def test_exit_line_wrapper_warns_without_remain_on_exit(self):
        row = self.foreign_pane()
        self.table[0]['argv'] = ['/bin/bash', '-lc', 'fake-agent; printf "session exited"']
        self.ctx.dry_run = True
        adopt.adopt(self.ctx, 'default:' + row.pane_id, mode='reparent')
        self.assertEqual([w['code'] for w in self.ctx.warnings], ['adoption_wrapper'])
        self.assertFalse(row.unit)

    def test_plain_interactive_shell_does_not_warn(self):
        row = self.foreign_pane()
        adopt.adopt(self.ctx, 'default:' + row.pane_id, mode='reparent')
        self.assertEqual(self.ctx.warnings, [])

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
