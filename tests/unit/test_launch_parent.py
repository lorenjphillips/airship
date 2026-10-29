"""Launch ancestry survives placement and caller forwarding into saved and public state."""
import json
import os
import shlex
from unittest import mock

from airship import config, paths, store, transport
from airship.cli import main
from airship.core import state
from airship.framework.model import Framework, RoleDef
from airship.model import Caller, HostConfig, ROLE_PRESETS
from tests.unit.test_units import UnitFixture


class TestLaunchParent(UnitFixture):
    def test_launch_paths_local_and_forwarded(self):
        hosts = {name: HostConfig(id=name, ssh=name, slots=200, heavy_slots=200)
                 for name in ('local', 'host-b')}
        self.cfg.raw['hosts']['host-b'] = {'ssh': 'host-b'}
        worker = config.Config(raw={**self.cfg.raw, 'self': 'host-b'})
        fw = Framework(name='sample', roles={
            'task': RoleDef(name='task', runtime='fake', name_template='task', cwd={'strategy': 'none'}),
            'runner': RoleDef(name='runner', runtime='none', run='/tmp/runner.py',
                              name_template='runner', cwd={'strategy': 'none'}),
        })
        calls = []

        def overrides(cfg, host, caller=None):
            values = {'cfg': cfg, 'host_id': host, 'host': hosts[host], 'fw': fw}
            if caller is not None:
                values['caller'] = caller
            return values

        def remote(cfg, host, argv, **kwargs):
            # Exercise the real SSH environment encoding and receiving caller resolver.
            command = transport.ssh_argv(cfg, host, argv)[-1]
            prefixes = shlex.split(command)
            env = dict(item.split('=', 1) for item in prefixes[:2])
            self.assertEqual(json.loads(env['AIRSHIP_CALLER'])['unit'], expected)
            calls.append(host)
            with mock.patch.dict(os.environ, env), mock.patch('airship.config.load', return_value=worker):
                return main.dispatch(argv, overrides(worker, 'host-b'))

        with mock.patch.dict(os.environ, {'HOME': self.tmp, 'TMUX': '', 'TMUX_PANE': '',
                                         'AIRSHIP_UNIT': '', 'AIRSHIP_FORWARDED': '0',
                                         'AIRSHIP_CALLER': ''}), \
                mock.patch('airship.inventory.self_id', side_effect=lambda cfg=None: (cfg or config.load()).raw['self']), \
                mock.patch('airship.inventory.get', side_effect=lambda cfg, h: hosts[h]), \
                mock.patch('airship.inventory.hosts', return_value=list(hosts.values())), \
                mock.patch('airship.inventory.is_local', side_effect=lambda cfg, h: h == cfg.raw['self']), \
                mock.patch('airship.core.placement.place', side_effect=lambda *a, **kw: destination), \
                mock.patch('airship.framework.loader.sync'), \
                mock.patch.object(transport, 'call', side_effect=remote):
            for caller_role in ('orchestrator', 'lane', 'agent', None):
                expected = 'planner' if caller_role else None
                caller = (Caller(kind='unit', unit=expected, role=caller_role, host='local',
                                 caps=ROLE_PRESETS[caller_role]) if caller_role else Caller(host='local'))
                for route in ('local', 'explicit', 'auto'):
                    destination = 'local' if route == 'local' else 'host-b'
                    for path in ('lane-role', 'lane-runner', 'lane-run', 'start-lane',
                                 'start-agent', 'start-role'):
                        name = f'child-{caller_role or "operator"}-{route}-{path}'
                        # Keep names within the public unit-name limit.
                        name = name.replace('orchestrator', 'orch')
                        with self.subTest(caller=caller_role, route=route, path=path):
                            if path in ('lane-role', 'lane-runner'):
                                argv = ['lane', 'runner' if path == 'lane-runner' else 'task', '--name', name]
                            elif path == 'lane-run':
                                argv = ['lane', 'run', name]
                            else:
                                role = {'start-lane': 'lane', 'start-agent': 'agent', 'start-role': 'task'}[path]
                                argv = ['start', name, '--role', role, '--runtime', 'fake']
                            if path not in ('lane-role', 'lane-runner'):
                                argv += ['--cwd', self.cwd]
                            argv += ['--host', 'auto' if route == 'auto' else destination, '--json']
                            if path == 'lane-run':
                                argv += ['--', 'tool', '--flag']
                            before = len(calls)
                            result = main.dispatch(argv, overrides(self.cfg, 'local', caller))
                            self.assertTrue(result.ok, result.error)
                            self.assertEqual(len(calls) - before, int(route != 'local'))
                            self.assertEqual(result.data['unit']['parent'], expected)
                            self.assertEqual(state.get(name)['parent'], expected)
                            self.assertEqual(store.read_json(paths.unit_dir(name) / 'spec.json')['parent'], expected)
                            target_cfg = self.cfg if destination == 'local' else worker
                            for read in (['show', name], ['status']):
                                public = main.dispatch([*read, '--json'], overrides(target_cfg, destination, Caller()))
                                self.assertTrue(public.ok, public.error)
                                row = (public.data['unit'] if read[0] == 'show' else
                                       next(u for h in public.data['hosts'] for u in h['units'] if u['name'] == name))
                                self.assertEqual(row['parent'], expected)
