"""CLI surfaces with core/transport seams patched; never start real runtimes or tmux."""
import argparse
import io
import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock
from airship import config, errors, util
from airship.cli import catalog, guide, main, text
from airship.framework import loader
from airship.model import Caller, Envelope, HostConfig, Unit


class TestCLIFrameworkWiring(unittest.TestCase):
    def setUp(self):
        self.enterContext(mock.patch.dict(main.LOADERS, {"fw": lambda ctx: loader.load(ctx.cfg)}))
        self.tmp=tempfile.TemporaryDirectory()
        self.env=mock.patch.dict(os.environ,{'AIRSHIP_HOME':self.tmp.name})
        self.env.start()
        self.cfg=config.Config()
        self.overrides={'cfg':self.cfg,'host_id':'local','host':HostConfig(id='local'),'caller':Caller()}
        self.inventory=mock.patch('airship.inventory.hosts',return_value=[HostConfig(id='local')])
        self.inventory.start()

    def tearDown(self):
        self.inventory.stop();self.env.stop();self.tmp.cleanup()

    def dispatch(self,*argv,**values):
        return main.dispatch(list(argv),{**self.overrides,**values})

    def test_discovery_outputs_match_schemas_and_are_never_interactive(self):
        for argv in [('commands',),('commands','--all'),('help','send'),('schema',),('framework','describe'),('framework','ls'),('framework','show','--resolved'),('role','ls'),('tiers','ls'),('whoami',),('guide',)]:
            env=self.dispatch(*argv)
            with self.subTest(argv=argv):
                self.assertTrue(env.ok,env.error)
                spec,_=main.parse(list(argv))
                doc=catalog.load_schema(spec.output_schema)
                self.assertEqual(util.schema_errors(doc['$defs']['data_'+'_'.join(spec.path)],env.data,root=doc),[])
        env=self.dispatch('framework','show','--resolved')
        self.assertEqual(env.data['resolved']['roles']['build']['$from'],'default@1.0.0')

    def test_every_shipped_lane_role_dry_runs_without_the_forge(self):
        from airship.model import Capacity
        from tests.fakes import FakeServer
        fw=loader.load(self.cfg)
        lanes=[r for r in fw.roles.values() if r.kind=='lane']
        self.assertGreaterEqual(len(lanes),3)
        path=os.pathsep.join(p for p in os.environ.get('PATH','').split(os.pathsep) if not (Path(p)/'gh').exists())
        with mock.patch.dict(os.environ,{'PATH':path}), mock.patch('airship.host.tmux.managed',return_value=FakeServer()), \
             mock.patch('airship.core.placement.capacity',return_value=Capacity(slots=2,used=0,mem_free_pct=50,disk_free_gb=100)):
            for role in lanes:
                ref=[] if role.ref.type=='none' else ['7']
                with self.subTest(role=role.name):
                    env=self.dispatch('lane',role.name,*ref,'--dry-run',fw=fw)
                    self.assertTrue(env.ok,env.error)
                    self.assertTrue(env.data['dry_run'])
                    self.assertTrue(env.data['unit']['name'])
                    self.assertTrue(any(c['id']=='slot' for c in env.data['preflight']))
                    self.assertTrue(text.render('lane',env.data).startswith('would launch '))

    def test_explicit_host_dry_run_failure_lists_only_destination(self):
        from airship.model import Capacity
        from tests.fakes import FakeServer
        fw = loader.load(self.cfg)
        from airship.framework.model import RoleDef
        fw.roles['build'] = RoleDef('build', kind='lane', name_template='worker')
        def remote(cfg, host, argv, **kw):
            self.assertEqual(host, 'build-box')
            with mock.patch.dict(os.environ, {'AIRSHIP_FORWARDED': '1'}):
                return self.dispatch(*argv, fw=fw, host_id='build-box', host=HostConfig('build-box'))
        with mock.patch('airship.core.placement.capacity', return_value=Capacity(slots=0)), \
             mock.patch('airship.host.tmux.managed', return_value=FakeServer()), \
             mock.patch('airship.inventory.is_local', return_value=False), \
             mock.patch('airship.transport.call', side_effect=remote) as call:
            env = self.dispatch('start', 'worker', '--role', 'build', '--host', 'build-box', '--dry-run', fw=fw)
        self.assertTrue(env.ok, env.error)
        call.assert_called_once()
        slot = next(r for r in env.data['preflight'] if r['id'] == 'slot')
        self.assertEqual(slot['level'], 'fail')
        self.assertEqual(slot['detail']['host'], 'build-box')
        self.assertNotIn('forward again', str(env.data))
        self.assertNotIn('local', str(env.data['preflight']))

    def test_start_framework_lane_defaults_local_and_preserves_explicit_auto(self):
        fw = loader.load(self.cfg)
        from airship.framework.model import RoleDef
        fw.roles['build'] = RoleDef('build', kind='lane', name_template='worker')
        unit = Unit('worker', 'local', role='lane')
        for host_args, expected in (([], 'local'), (['--host', 'auto'], 'auto')):
            with mock.patch('airship.core.units.start', return_value=unit) as start, \
                 mock.patch('airship.core.status.unit_json', return_value={'name': 'worker', 'role': 'lane'}):
                env = self.dispatch('start', 'worker', '--role', 'build', '--idle', *host_args, fw=fw)
            self.assertTrue(env.ok, env.error)
            self.assertEqual(start.call_args.args[1].host, expected)

    def test_missing_framework_warning_and_needed_policy_error(self):
        cfg=config.Config(raw={'framework':'missing','self':'local','hosts':{'local':{}}})
        for argv in [('version',),('guide',),('role','ls')]:
            env=self.dispatch(*argv,cfg=cfg)
            self.assertTrue(env.ok,env.error)
            self.assertTrue(any(w['code']=='framework_missing' for w in env.warnings))
        for argv in [('lane','build','42'),('start','unit','--tier','best')]:
            env=self.dispatch(*argv,cfg=cfg)
            self.assertEqual((env.exit_code,env.error['code']),(14,'framework_missing'))

    def test_lane_calls_public_launch_service_and_returns_permission_ux(self):
        unit=Unit(name='build-task',host='local',role='lane',runtime='stub',kind='runner',permission='ask')
        with mock.patch('airship.repo.identity.identity',return_value={'name':'app','default_branch':'main'}), mock.patch('airship.core.units.start',return_value=unit) as start, mock.patch('airship.core.status.unit_json',return_value={'id':unit.id,'name':unit.name}):
            env=self.dispatch('lane','build','task','--runtime','stub')
        self.assertTrue(env.ok,env.error)
        spec=start.call_args.args[1]
        self.assertEqual(spec.framework_role,'build')
        self.assertEqual(spec.worktree['ref'],'task')
        self.assertEqual(env.data['permissions']['mode'],'ask')
        self.assertIn('attach',env.data)

    def test_dynamic_catalog_choices(self):
        env=self.dispatch('commands')
        self.assertTrue(env.ok,env.error)
        lane=next(row for row in env.data['commands'] if row['path']==['lane'])
        arg=next(a for a in lane['args'] if a['name']=='role')
        self.assertEqual(set(arg['choices']),{'orchestrator','build','review','resolve','gate'})

    def test_remote_route_uses_transport_and_preserves_envelope(self):
        answer=Envelope(command='version',host='box-b',data={'version':'1.0.0'})
        with mock.patch('airship.inventory.is_local',return_value=False), mock.patch('airship.transport.call',return_value=answer) as call:
            env=self.dispatch('version','--host','box-b')
        self.assertEqual(env.host,'box-b')
        self.assertEqual(call.call_args.args[2],['version'])

    def test_chat_actions_forward_targets_revisions_and_verbatim_text(self):
        self.cfg.raw.update(self="local", hosts={"local": {}, "box-b": {"ssh": "box-b"}})
        for argv in [("interrupt", "box-b:worker"),
                     ("queue", "edit", "box-b:worker", "message-id", "--revision", "7", "--text", "  exact text  "),
                     ("queue", "reorder", "box-b:worker", "second", "first", "--revision", "9")]:
            answer = Envelope(command=argv[0], host="box-b", data={"result": "interrupted"})
            with mock.patch('airship.inventory.hosts', return_value=[HostConfig(id='local'), HostConfig(id='box-b', ssh='box-b')]), mock.patch('airship.inventory.is_local', return_value=False), mock.patch('airship.transport.call', return_value=answer) as call:
                result = self.dispatch(*argv)
            self.assertTrue(result.ok, result.error)
            forwarded = call.call_args.args[2]
            self.assertIn("worker", forwarded)
            self.assertNotIn("box-b:worker", forwarded)
            if "--revision" in argv: self.assertEqual(forwarded[forwarded.index("--revision") + 1], argv[argv.index("--revision") + 1])
            if "--text" in argv: self.assertEqual(forwarded[forwarded.index("--text") + 1], "  exact text  ")

    def test_raw_schema_and_injected_stdin_without_touching_process_stdin(self):
        env=self.dispatch('schema','envelope','--raw')
        self.assertEqual(env.data['$id'],'airship/v1/envelope')
        payload=io.BytesIO(b'{"text":"example"}')
        with mock.patch('airship.cli.main.resolve_handler',return_value=lambda c,a: {'input':json.load(c.stdin)}):
            env=self.dispatch('_host','apply',stdin=payload)
        self.assertTrue(env.ok,env.error)
        self.assertEqual(env.data['input'],{'text':'example'})

    def test_framework_validate_exit_and_dry_runs_change_no_user_files(self):
        env=self.dispatch('framework','validate','missing')
        self.assertEqual((env.exit_code,env.error['code']),(14,'framework_checks_failed'))
        env=self.dispatch('framework','new','mine','--dry-run')
        self.assertTrue(env.ok,env.error)
        self.assertFalse(Path(self.tmp.name,'frameworks/mine').exists())
        env=self.dispatch('framework','use','none','--dry-run')
        self.assertTrue(env.ok,env.error)
        self.assertFalse(Path(self.tmp.name,'config.json').exists())

    def test_text_status_peek_decisions_and_permission_modes(self):
        self.assertEqual(text.render('peek',{'screen':'exact\ntext'}),'exact\ntext')
        self.assertIn('FULL ACCESS',text.render('lane',{'unit':{'name':'build-task','host':'local','permission':'unattended'}}))
        status={'hosts':[{'id':'local','label':'Local','permissions':{'mode':'ask'},'units':[{'host':'local','name':'worker','role':'lane','activity':'idle'}]}]}
        self.assertIn('asks first',text.render('status',status))
        self.assertIn('worker',text.render('status',status))
        self.assertIn('recommend:',text.render('decisions ls',{'decisions':[{'id':'d-1','question':'Question','recommendation':'Answer'}]}))
