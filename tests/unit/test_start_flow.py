"""Prompt-first starts use the same role compiler, defaults and transport as named starts."""
from unittest import mock
from pathlib import Path
from airship import errors, paths, store
from airship.cli import main
from airship.core import units, state
from airship.framework import loader
from tests.unit.test_units import UnitFixture


class TestStartFlow(UnitFixture):
    def args(self, *argv):
        return main.parse(['start', '--runtime', 'claude', '--host', 'local', '--cwd', self.cwd, *argv])[1]

    def test_unnamed_idle_agent_launches_and_skips_existing_names(self):
        self.launch('agent-1')
        one = units.cmd_start(self.ctx, self.args('--idle'))
        two = units.cmd_start(self.ctx, self.args('--idle'))
        self.assertEqual(one['unit']['name'], 'agent-2')
        self.assertEqual(two['unit']['name'], 'agent-3')
        spec = store.read_json(paths.unit_dir('agent-2') / 'spec.json')
        self.assertIsNone(spec['prompt'])
        self.assertIsNone(spec['prompt_file'])
        self.assertTrue(spec['worktree']['start_idle'])

    def test_dry_run_does_not_consume_name_or_write_state(self):
        self.ctx.dry_run = True
        one = units.cmd_start(self.ctx, self.args('--idle'))
        two = units.cmd_start(self.ctx, self.args('--idle'))
        self.assertEqual(one['unit']['name'], two['unit']['name'])
        self.assertFalse(paths.start_counter().exists())
        self.assertFalse(paths.unit_state(one['unit']['name']).exists())

    def compiled(self, *argv):
        loader.extract_builtins()
        self.cfg.raw['framework'] = 'default'
        with mock.patch('airship.runtimes.names', return_value=['claude', 'codex', 'fake']):
            self.ctx.set('fw', loader.load(self.cfg))
            self.assertIn('orchestrator', self.ctx.fw.roles, self.ctx.fw.warnings)
        with mock.patch('airship.framework.exec.call', return_value={}), \
             mock.patch.object(units, 'start', side_effect=lambda ctx, spec, **kw: spec), \
             mock.patch.object(units, '_start_result', side_effect=lambda ctx, spec: spec):
            return units.cmd_start(self.ctx, self.args('--role', 'orchestrator', *argv))

    def test_role_template_and_kickoff_preserved_unless_idle(self):
        normal = self.compiled()
        idle = self.compiled('--idle')
        self.assertEqual(normal.name, 'orchestrator')
        self.assertNotEqual(normal.name, idle.name)
        self.assertTrue(normal.prompt)
        self.assertIsNone(idle.prompt)
        self.assertIsNone(idle.prompt_file)
        self.assertEqual(idle.cwd, self.cwd)
        self.assertTrue(idle.brief)
        self.assertEqual(idle.cwd_strategy, "caller")
        self.assertEqual(self.compiled("isolated", "--idle", "--worktree").cwd_strategy, "worktree")
        self.assertEqual(self.compiled('chosen', '--idle').name, 'chosen')

    def test_idle_survives_remote_recompilation_without_kickoff(self):
        original = self.compiled('--idle')
        argv = units._remote_start_argv(original, None, None)
        self.assertIn('--idle', argv)
        self.assertNotIn('--prompt', argv)
        self.assertEqual(argv[argv.index('--cwd') + 1], self.cwd)
        args = main.parse(argv)[1]
        with mock.patch('airship.framework.exec.call', return_value={}), \
             mock.patch.object(units, 'start', side_effect=lambda ctx, spec, **kw: spec), \
             mock.patch.object(units, '_start_result', side_effect=lambda ctx, spec: spec):
            remote = units.cmd_start(self.ctx, args)
        self.assertEqual(remote.name, original.name)
        self.assertIsNone(remote.prompt)
        self.assertEqual(remote.cwd, original.cwd)

    def test_idle_and_prompt_are_mutually_exclusive(self):
        with self.assertRaises(errors.AirshipError):
            self.args('--idle', '--prompt', 'first message')


class TestDefaultCwd(UnitFixture):
    def test_root_cwd_falls_back_to_home(self):
        with mock.patch('os.getcwd', return_value='/'):
            self.assertEqual(paths.default_cwd(), str(paths.Path.home()))
        with mock.patch('os.getcwd', return_value=self.cwd):
            self.assertEqual(paths.default_cwd(), self.cwd)


class TestStartWorktreeGuard(UnitFixture):
    def setUp(self):
        super().setUp()
        self.owner = self.launch('owner')
        state.update(self.owner.name, owns_worktree=True)

    def start_folder(self, name='visitor', *options, cwd=None):
        args = main.parse(['start', name, '--runtime', 'claude', '--cwd', cwd or self.cwd,
                           *options])[1]
        return units.cmd_start(self.ctx, args)

    def test_refusal_names_owner_and_has_override_hint_before_launch(self):
        error = self.assertCode('worktree_in_use', self.start_folder)
        self.assertEqual(error.exit_code, 6)
        self.assertIn('local:owner', str(error))
        self.assertIn('--allow-shared-worktree', error.hint)
        self.assertEqual(error.details['owner'], 'local:owner')
        self.assertFalse(paths.unit_dir('visitor').exists())
        self.assertFalse(self.server.has_session('visitor'))

    def test_override_allows_shared_folder_without_transferring_ownership(self):
        out = self.start_folder('visitor', '--allow-shared-worktree')
        self.assertEqual(out['unit']['dir'], str(Path(self.cwd).resolve()))
        self.assertFalse(state.get('visitor')['owns_worktree'])
        self.assertTrue(state.get('owner')['owns_worktree'])

    def test_subdirectory_and_symlink_are_guarded_but_sibling_is_not(self):
        sub = Path(self.cwd) / 'src'
        sub.mkdir()
        link = Path(self.tmp) / 'alias'
        link.symlink_to(sub, target_is_directory=True)
        for cwd in (str(sub), str(link)):
            with self.subTest(cwd=cwd):
                self.assertCode('worktree_in_use', self.start_folder, cwd=cwd)
        sibling = Path(self.cwd + '-other')
        sibling.mkdir()
        self.assertEqual(self.start_folder(cwd=str(sibling))['unit']['dir'], str(sibling.resolve()))

    def test_default_directory_and_dry_run_are_guarded(self):
        args = main.parse(['start', 'visitor', '--runtime', 'claude'])[1]
        with mock.patch('airship.paths.default_cwd', return_value=self.cwd):
            self.assertCode('worktree_in_use', units.cmd_start, self.ctx, args)
        self.ctx.dry_run = True
        self.assertCode('worktree_in_use', self.start_folder)
        self.assertTrue(self.start_folder('visitor', '--allow-shared-worktree')['dry_run'])
        self.assertFalse(paths.unit_dir('visitor').exists())

    def test_stopped_dead_missing_replaced_and_finished_owners_do_not_block(self):
        row = self.server.rows[self.owner.pane_id]
        for condition in ('stopped', 'dead', 'missing', 'replaced', 'finished', 'unowned', 'other_host'):
            with self.subTest(condition=condition):
                state.update('owner', state='stopped' if condition == 'stopped' else 'idle',
                             owns_worktree=condition != 'unowned',
                             host='host-b' if condition == 'other_host' else 'local')
                row.pane_dead = condition == 'dead'
                old_pid = row.pane_pid
                if condition == 'replaced':
                    row.pane_pid += 1
                if condition == 'missing':
                    self.server.rows.pop(row.pane_id)
                self.server.screens[row.pane_id] = '[airship: owner exited (0)]' if condition == 'finished' else '>'
                self.start_folder('visitor-' + condition)
                self.server.kill_session('visitor-' + condition)
                state.delete('visitor-' + condition)
                row.pane_pid = old_pid
                self.server.rows[row.pane_id] = row

    def test_new_worktree_is_unaffected(self):
        new = Path(self.tmp) / 'new-worktree'
        new.mkdir()
        with mock.patch('airship.repo.worktree.prepare', return_value=(str(new), True)):
            out = self.start_folder('isolated', '--worktree')
        self.assertEqual(out['unit']['dir'], str(new.resolve()))

    def test_internal_starts_restart_and_reparent_keep_workspace_behavior(self):
        from airship.core import adopt
        args = main.parse(['lane', 'run', 'internal', '--cwd', self.cwd, '--', 'echo', 'hello'])[1]
        units.cmd_lane_run(self.ctx, args)
        units.restart(self.ctx, 'internal')
        pane = self.foreign_pane()
        adopted = adopt.adopt(self.ctx, 'default:' + pane.pane_id, name='adopted', mode='reparent')
        self.assertEqual(adopted.dir, str(Path(self.cwd).resolve()))

    def test_forwarded_start_checks_destination_and_preserves_override(self):
        from airship.context import Ctx
        from airship.model import Envelope
        controller = Ctx(cfg=self.cfg, host_id='controller')
        controller.set('fw', self.ctx.fw)
        controller.set('host', self.host)
        controller.set('caller', self.ctx.caller)
        self.ctx.forwarded = True
        calls = []

        def remote(cfg, host, argv):
            calls.append(argv)
            try:
                with mock.patch('airship.inventory.is_local', return_value=True):
                    data = units.cmd_start(self.ctx, main.parse(argv)[1])
                return Envelope(command='start', host='local', ok=True, data=data)
            except errors.AirshipError as error:
                return Envelope(command='start', host='local', ok=False, error=error.to_json())

        with mock.patch('airship.core.placement.place', return_value='local'), \
             mock.patch('airship.inventory.is_local', return_value=False), \
             mock.patch('airship.transport.call', side_effect=remote):
            for override in (False, True):
                options = ['--allow-shared-worktree'] if override else []
                args = main.parse(['start', 'remote-visitor', '--runtime', 'claude',
                                   '--host', 'local', '--cwd', self.cwd, *options])[1]
                if override:
                    result = units.cmd_start(controller, args)
                    self.assertEqual(result['unit']['name'], 'remote-visitor')
                else:
                    error = self.assertCode('worktree_in_use', units.cmd_start, controller, args)
                    self.assertIn('local:owner', str(error))
                self.assertEqual('--allow-shared-worktree' in calls[-1], override)

    def test_forwarded_framework_start_retains_folder_guard_and_worktree_choice(self):
        from airship.model import UnitSpec, Caps
        spec = UnitSpec(name='task', role='lane', framework_role='custom',
                        caps=Caps(oneshot=True), cwd=self.cwd, cwd_strategy='caller')
        for override in (False, True):
            argv = units._remote_start_argv(spec, None, None, allow_shared_worktree=override)
            command, args = main.parse(argv)
            self.assertEqual(command.name, 'start')
            self.assertEqual(args.cwd, self.cwd)
            self.assertEqual(args.allow_shared_worktree, override)
        spec.cwd_strategy = 'worktree'
        argv = units._remote_start_argv(spec, None, None, allow_shared_worktree=False)
        self.assertTrue(main.parse(argv)[1].worktree)
        spec.cwd_strategy = 'caller'
        self.assertEqual(units._remote_start_argv(spec, None, None)[:2], ['lane', 'custom'])
