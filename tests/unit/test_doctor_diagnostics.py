"""Mesh and account diagnostics using fake transport and native status results only."""
import json
from types import SimpleNamespace
from unittest import mock

from airship import VERSION, errors, store, paths, util
from airship.host import _context, tmux
from airship.install import doctor, hosts
from airship.model import Check, Envelope, Report
from airship.runtimes.claude.adapter import Claude
from tests.fakes.transport import FakeTransport
from tests.unit.test_config_install_config import HomeTest


class TestMesh(HomeTest):
    def setUp(self):
        super().setUp()
        self.cfg.raw['hosts']['desk']['ssh'] = 'controller-route'

    def mesh(self, result):
        def respond(host, argv):
            if argv == ['version']:
                return Envelope('version', host, data={'version': VERSION})
            self.assertEqual(argv, ['host', 'check', 'desk'])
            return result
        with FakeTransport({'box-a': respond}).installed():
            return {row.id: row for row in doctor._mesh(self.cfg)}

    def test_reachable_peer_retains_failed_checks_and_their_remedies(self):
        report = Report([Check('runtime.claude.login', 'fail', 'claude: not logged in (managed context)',
                              detail='shell context: logged in; credential stores differ',
                              remedy='airship runtimes sign-in claude --host desk'),
                         Check('python', 'fail', 'Python is too old', remedy='install Python 3.12'),
                         Check('tmux', 'pass', 'tmux works')]).to_json()
        rows = self.mesh(Envelope('host check', 'box-a', data={'hosts': {'desk': report}}))
        self.assertEqual(rows['mesh.box-a.desk'].level, 'pass')
        self.assertIsNone(rows['mesh.box-a.desk'].remedy)
        login = rows['mesh.box-a.desk.runtime.claude.login']
        self.assertEqual(login.level, 'fail')
        self.assertIn('claude', login.title)
        self.assertEqual(login.detail, report['checks'][0]['detail'])
        self.assertEqual(login.remedy, 'airship runtimes sign-in claude --host desk')
        self.assertEqual(rows['mesh.box-a.desk.python'].remedy, 'install Python 3.12')
        self.assertFalse(any('SSH' in (row.remedy or '') for row in rows.values()))
        self.assertNotIn('mesh.box-a.desk.tmux', rows)

    def test_unreachable_peer_has_only_reachability_failure(self):
        rows = self.mesh(Envelope('host check', 'box-a', ok=False,
                                  error=errors.unreachable('peer unavailable').to_json()))
        row = rows['mesh.box-a.desk']
        self.assertEqual(row.level, 'fail')
        self.assertIn('SSH alias', row.remedy)
        self.assertNotIn('mesh.box-a.desk.check', rows)

    def test_reachable_peer_command_error_is_not_an_ssh_failure(self):
        rows = self.mesh(Envelope('host check', 'box-a', ok=False,
                                  error=errors.refused('version mismatch', 'version_skew', hint='airship host deploy desk').to_json()))
        self.assertEqual(rows['mesh.box-a.desk'].level, 'pass')
        self.assertEqual(rows['mesh.box-a.desk.check'].remedy, 'airship host deploy desk')
        self.assertFalse(any('SSH' in (row.remedy or '') for row in rows.values()))


class TestCredentials(HomeTest):
    def setUp(self):
        super().setUp()
        store.write_json(paths.install_file(), {'initialized': True})
        runtime = Claude()
        tool = SimpleNamespace(installed=True, version='1', path='/runtime', remedy=None)
        for patch in (
            mock.patch('airship.runtimes.names', return_value=['claude']),
            mock.patch('airship.runtimes.get', return_value=runtime),
            mock.patch.object(runtime, 'check', return_value=tool),
            mock.patch.object(runtime, 'probe', return_value={}),
            mock.patch('airship.host.platform.python_status', return_value=Check('python', 'pass', 'Python')),
            mock.patch('airship.host.platform.power_status', return_value={}),
            mock.patch('airship.host.platform.os_name', return_value='macos'),
            mock.patch('airship.host.scheduler.status', return_value={}),
            mock.patch.object(tmux, 'version', return_value=(3, 5)),
        ):
            self.enterContext(patch)

    def test_split_credentials_are_explained_by_doctor_and_host_check(self):
        for managed, shell in ((False, True), (True, False)):
            with self.subTest(managed=managed), \
                 mock.patch.object(tmux.Server, 'running', return_value=True), \
                 mock.patch.object(_context, '_run', return_value=util.Proc(0 if managed else 1, json.dumps({'loggedIn': managed, 'secret': 'discard-me'}), '')), \
                 mock.patch.object(util, 'run', return_value=util.Proc(0 if shell else 1, json.dumps({'loggedIn': shell, 'secret': 'discard-me'}), '')) as probe:
                direct = doctor.doctor(self.ctx).to_json()
                host = hosts.check(self.ctx, 'desk')['hosts']['desk']
            for report in (direct, host):
                row = next(row for row in report['checks'] if row['id'] == 'runtime.claude.login')
                self.assertEqual(row['level'], 'pass' if managed else 'fail')
                self.assertIn('managed context', row['title'])
                self.assertIn('shell context: ' + ('logged in' if shell else 'not logged in'), row['detail'])
                self.assertIn('login keychain', row['detail'])
                self.assertIn('file credentials', row['detail'])
                self.assertEqual(row['remedy'], None if managed else 'airship runtimes sign-in claude --host desk')
                self.assertNotIn('discard-me', json.dumps(report))
            self.assertEqual(probe.call_args.args[0], ['claude', 'auth', 'status', '--json'])

    def test_managed_probe_failure_stays_unknown_without_shell_comparison(self):
        with mock.patch.object(tmux.Server, 'running', return_value=True), \
             mock.patch.object(tmux, '_invoke', return_value=util.Proc(1, '', 'unavailable')), \
             mock.patch.object(util, 'run') as shell:
            report = doctor.doctor(self.ctx)
        row = next(row for row in report.checks if row.id == 'runtime.claude.login')
        self.assertEqual(row.level, 'info')
        self.assertIn('login state unknown (managed context)', row.detail)
        shell.assert_not_called()

    def test_no_server_reports_shell_context_and_never_starts_server(self):
        with mock.patch.object(tmux.Server, 'running', return_value=False), \
             mock.patch.object(util, 'run', return_value=util.Proc(1, '{"loggedIn":false}', '')) as shell, \
             mock.patch.object(tmux, '_invoke', side_effect=AssertionError('no tmux mutation')):
            report = doctor.doctor(self.ctx)
        row = next(row for row in report.checks if row.id == 'runtime.claude.login')
        self.assertEqual(row.level, 'fail')
        self.assertIn('shell context; no managed tmux server', row.detail)
        self.assertEqual(shell.call_count, 1)
