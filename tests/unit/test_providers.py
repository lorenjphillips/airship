"""Provider tests use synthetic credentials, mocked HTTP and disposable homes only."""
import io
import json
import os
import shlex
from dataclasses import replace
from pathlib import Path
from unittest.mock import patch, MagicMock

from airship import config, errors, paths, secrets, store, util
from airship.cli import catalog, envelope, main
from airship.core import models, providers, units, state
from airship.model import LaunchSpec, UnitSpec, Caps, LaunchPlan
from airship.runtimes.codex.adapter import Codex
from tests.unit.test_units import UnitFixture


class TestProviders(UnitFixture):
    def setUp(self):
        super().setUp()
        self.addCleanup(secrets._values.clear)
        self.stack.enter_context(patch('airship.secrets.sys.platform', 'linux'))
        self.record = {'id': 'endpoint', 'name': 'Example endpoint', 'base_url': 'https://host.example/v1',
                       'wire_api': 'responses', 'headers': {'X-Title': 'Airship'}, 'models': ['sample-model']}
        self.cfg.raw['providers'] = {'endpoint': self.record}
        self.rt.caps = replace(self.rt.caps, custom_providers=True)
        secrets.set_('endpoint', 'synthetic-provider-credential')

    def args(self, *argv):
        return main.parse(['providers', *argv])[1]

    def test_file_permissions_and_redaction(self):
        self.assertEqual(paths.provider_secret('endpoint').stat().st_mode & 0o777, 0o600)
        self.assertEqual(paths.secrets_dir().stat().st_mode & 0o777, 0o700)
        value = secrets.get('endpoint')
        self.assertEqual(value, 'synthetic-provider-credential')
        store.write_json(paths.unit_state('example'), {'value': value})
        util.log(value)
        env = envelope.ok('providers ls', 'local', {'value': value})
        for text in (paths.unit_state('example').read_text(), paths.log_file().read_text(), json.dumps(env.to_json())):
            self.assertNotIn(value, text)
            self.assertIn('[redacted]', text)
        paths.provider_secret('endpoint').chmod(0o644)
        self.assertFalse(secrets.available('endpoint'))

    def test_reject_urls_and_secret_headers(self):
        for url in ['https://user:password@host.example/v1', 'file:///tmp/x', 'https://host.example/v1?key=secret',
                    'https://host.example/#fragment', 'http://', 'https://host.example:wrong', 'https://host.example/\npath']:
            self.assertCode('invalid_provider', config.validate_provider, 'endpoint', {**self.record, 'base_url': url})
        for name in ['Authorization', 'X-API-Key', 'Cookie', 'X-Token']:
            self.assertCode('invalid_provider', config.validate_provider, 'endpoint', {**self.record, 'headers': {name: 'secret'}})
        self.assertTrue(config.validate({'providers': {'endpoint': {**self.record, 'api_key': 'secret'}}}))

    def test_models_never_fetch_implicitly_and_keep_sources(self):
        with patch('urllib.request.OpenerDirector.open', side_effect=AssertionError('unexpected network')):
            rows = models.roster(self.ctx, 'fake', refresh=True)
            custom = next(m for m in rows if m.provider == 'endpoint')
            self.assertEqual(custom.sources, ['provider', 'manual'])
            resolved = models.resolve(self.ctx, 'agent', 'fake', {'provider': 'endpoint', 'model': 'sample-model'})
            self.assertEqual(resolved['provider'], 'endpoint')
            self.assertIsNone(resolved['ctx_window'])
            self.assertIsNone(resolved['ctx_limit'])

    def test_fetch_single_request_and_preserve_manual_models(self):
        response = MagicMock()
        response.__enter__.return_value.read.return_value = b'{"data":[{"id":"fetched-model"}]}'
        opener = MagicMock()
        opener.open.return_value = response
        with patch('airship.core.providers.request.build_opener', return_value=opener):
            self.assertTrue(providers.cmd_providers_test(self.ctx, self.args('test', 'endpoint'))['connected'])
            opener.open.assert_called_once()
            self.assertFalse(paths.provider_models().exists())
            opener.open.reset_mock()
            result = providers.cmd_providers_models(self.ctx, self.args('models', 'endpoint', '--refresh'))
            opener.open.assert_called_once()
            self.assertEqual([m['id'] for m in result['models']], ['sample-model', 'fetched-model'])
            req = opener.open.call_args.args[0]
            self.assertEqual(req.full_url, 'https://host.example/v1/models')
            self.assertEqual(req.get_method(), 'GET')
            self.assertEqual(req.get_header('Authorization'), 'Bearer synthetic-provider-credential')

    def test_http_error_never_echoes_response_or_credentials(self):
        with patch('airship.core.providers.request.build_opener') as build:
            build.return_value.open.side_effect = OSError('synthetic-provider-credential')
            error = self.assertCode('provider_request_failed', providers.cmd_providers_test, self.ctx, self.args('test', 'endpoint'))
        self.assertNotIn('synthetic-provider-credential', json.dumps(error.to_json()))

    def test_codex_plan_has_overrides_and_only_a_secret_reference(self):
        adapter = Codex()
        spec = LaunchSpec('example', 'agent', self.cwd, str(paths.unit_dir('example')),
                          model='sample-model', provider=self.record)
        with patch.object(adapter, 'probe', return_value={}):
            for plan in (adapter.launch(spec), adapter.resume(replace(spec, resume_id='session'))):
                self.assertIn('model_provider="airship_endpoint"', plan.argv)
                self.assertIn('model_providers.airship_endpoint.env_key="AIRSHIP_PROVIDER_KEY"', plan.argv)
                self.assertNotIn('synthetic-provider-credential', json.dumps(plan.to_json()))
                self.assertEqual(plan.secret_env, {'AIRSHIP_PROVIDER_KEY': 'endpoint'})
                script = units._launcher(UnitSpec('example'), plan, self.cwd, {}, Caps())
                self.assertIn('_provider-exec endpoint --', script)
                self.assertNotIn('synthetic-provider-credential', script)
        self.assertCode('provider_unsupported', adapter.launch, replace(spec, provider={**self.record, 'wire_api': 'chat'}))

    def test_helper_resolves_environment_only_at_exec(self):
        args = main.parse(['_provider-exec', 'endpoint', '--', 'fake-agent', '--model', 'sample-model'])[1]
        with patch('airship.core.providers.os.execvpe', side_effect=OSError()) as execute:
            self.assertCode('provider_unavailable', providers.cmd__provider_exec, self.ctx, args)
        argv = execute.call_args.args
        self.assertNotIn('synthetic-provider-credential', json.dumps(argv[:2]))
        self.assertEqual(argv[2]['AIRSHIP_PROVIDER_KEY'], 'synthetic-provider-credential')

    def test_launch_restart_and_remote_argv_keep_provider(self):
        unit = self.launch(provider='endpoint', model='sample-model', caps=Caps(restart=True))
        self.assertEqual(unit.provider, 'endpoint')
        self.assertEqual(self.rt.launched[-1].provider['id'], 'endpoint')
        self.assertEqual(state.get(unit.name)['provider'], 'endpoint')
        for path in paths.unit_dir(unit.name).rglob('*'):
            if path.is_file():
                self.assertNotIn('synthetic-provider-credential', path.read_text())
        units.restart(self.ctx, unit.name)
        self.assertEqual(self.rt.launched[-1].provider['id'], 'endpoint')
        spec = UnitSpec.from_json(store.read_json(paths.unit_dir(unit.name) / 'spec.json'))
        argv = units._remote_start_argv(spec, None, None)
        self.assertEqual(argv[argv.index('--provider') + 1], 'endpoint')
        self.assertCode('provider_in_use', providers.cmd_providers_rm, self.ctx, self.args('rm', 'endpoint'))

    def test_missing_key_and_unsupported_runtime_refuse_before_unit_files(self):
        secrets.remove('endpoint')
        self.assertCode('provider_key_missing', self.launch, provider='endpoint', model='sample-model')
        self.assertFalse(paths.unit_dir('worker').exists())
        self.rt.caps = replace(self.rt.caps, custom_providers=False)
        self.assertCode('provider_unsupported', self.launch, provider='endpoint', model='sample-model')

    def test_key_input_is_forwarded_as_stdin(self):
        self.ctx.stdin = io.StringIO('synthetic-provider-credential')
        spec, args = main.parse(['providers', 'key', 'endpoint', '--stdin', '--host', 'remote'])
        self.ctx.forwarded = False
        with patch('airship.inventory.is_local', return_value=False), patch('airship.transport.call', return_value=envelope.ok('providers key', 'remote', {})) as call:
            main._route(self.ctx, spec, args, ['providers', 'key', 'endpoint', '--stdin', '--host', 'remote'])
        self.assertEqual(call.call_args.kwargs['input'], 'synthetic-provider-credential')
        self.assertNotIn('synthetic-provider-credential', shlex.join(call.call_args.args[2]))

    def test_add_dry_run_never_reads_key_and_validates_config(self):
        self.ctx.dry_run = True
        self.ctx.stdin = MagicMock()
        result = providers.cmd_providers_add(self.ctx, self.args('add', 'new-endpoint', '--name', 'New endpoint', '--base-url', 'http://localhost:8000/v1', '--stdin', '--model', 'manual-model'))
        self.assertEqual(result['provider']['models'], ['manual-model'])
        self.ctx.stdin.read.assert_not_called()
        self.assertFalse(paths.config_file().exists())

    def test_macos_keychain_values_never_enter_process_argv(self):
        with patch('airship.secrets.sys.platform', 'darwin'), patch('airship.secrets.util.run', return_value=util.Proc(0, '', '')) as run:
            secrets.set_('endpoint', 'synthetic-provider-credential')
        argv = run.call_args.args[0]
        self.assertEqual(argv, ['/usr/bin/security', '-i'])
        self.assertNotIn('synthetic-provider-credential', shlex.join(argv))
        self.assertIn('synthetic-provider-credential', run.call_args.kwargs['input'])

    def test_destination_preflight_requires_matching_endpoint_and_local_key(self):
        from airship.model import Capacity
        from airship.moves import facts, checks
        spec = {'name': 'incoming', 'host': 'source', 'runtime': 'fake', 'role': 'agent',
                'cwd': self.cwd, 'provider': 'endpoint', 'model': 'sample-model',
                'provider_record': dict(self.record), 'model_source': 'config:models.fake.agent.model'}
        with patch.object(facts.placement, 'capacity', return_value=Capacity(mem_free_pct=80)), \
             patch.object(facts.platform, 'disk_free_gb', return_value=100), \
             patch.object(facts.platform, 'case_insensitive', return_value=False), \
             patch.object(facts, '_tools', return_value={}):
            ready = facts.dest_facts(self.ctx, spec, {})
            self.assertTrue(ready['session']['provider']['ready'])
            secrets.remove('endpoint')
            missing = facts.dest_facts(self.ctx, spec, {})
            row = next(row for row in checks.run_dest(missing, {}) if row.id == 'session.provider')
            self.assertEqual(row.level, 'fail')
            self.assertIn('provider_key_missing', row.detail)
            self.assertIn('providers key endpoint --stdin', row.remedy)
            secrets.set_('endpoint', 'synthetic-provider-credential')
            self.cfg.raw['providers']['endpoint']['base_url'] = 'https://different.example/v1'
            mismatch = facts.dest_facts(self.ctx, spec, {})
            self.assertEqual(mismatch['session']['provider']['code'], 'provider_unavailable')

    def test_add_reads_stdin_without_serializing_the_key(self):
        self.ctx.stdin = io.StringIO('second-synthetic-credential\n')
        args = self.args('add', 'second', '--name', 'Second endpoint', '--base-url', 'https://second.example/v1', '--stdin')
        with patch('airship.config.cmd_config_push', return_value={}):
            result = providers.cmd_providers_add(self.ctx, args)
        self.assertEqual(secrets.get('second'), 'second-synthetic-credential')
        self.assertNotIn('second-synthetic-credential', paths.config_file().read_text())
        self.assertNotIn('second-synthetic-credential', json.dumps(result))
        self.assertIn('second', config.load().raw['providers'])

    def test_model_defaults_do_not_write_absent_provider(self):
        import argparse
        with patch.object(models, '_save_changes') as save:
            models.cmd_models_use(self.ctx, argparse.Namespace(runtime='fake', model='sample-model', effort=None,
                                  provider=None, role='agent', tier=None, host=None))
        self.assertEqual(save.call_args.args[1], {'models.fake.agent.model': 'sample-model'})

    def test_redirect_does_not_forward_credentials(self):
        redirect = providers._NoRedirect()
        self.assertIsNone(redirect.redirect_request(None, None, 302, '', {}, 'https://different.example'))
