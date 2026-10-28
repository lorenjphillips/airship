"""Prompt-first starts use the same role compiler, defaults and transport as named starts."""
from unittest import mock
from airship import errors, paths, store
from airship.cli import main
from airship.core import units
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
