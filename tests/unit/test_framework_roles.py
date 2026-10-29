"""Role compilation stays policy-only and hands launch work to the CLI's core bridge."""
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock
from airship import config, errors, paths
from airship.cli import catalog, main
from airship.framework import loader, roles, tiers, render
from airship.model import Caller, HostConfig, ROLE_PRESETS


class TestFrameworkRoles(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.env = mock.patch.dict(os.environ, {'AIRSHIP_HOME':self.tmp.name})
        self.env.start()
        self.cfg = config.Config()
        spec, ns = main.parse(['lane','build','task'])
        self.ctx = main.make_ctx(spec, ns, json_mode=True, overrides={'cfg': self.cfg, 'host_id':'local',
             'caller':Caller(kind='unit',host='local',unit='planner',role='orchestrator',caps=ROLE_PRESETS['orchestrator']),
             'host':HostConfig(id='local')})
        self.ctx.set('fw', loader.load(self.cfg))
        self.repo = mock.patch('airship.repo.identity.identity', return_value={'name':'app','remote':'github.com/you/app','default_branch':'main'})
        self.repo.start()

    def tearDown(self):
        self.repo.stop()
        self.env.stop()
        self.tmp.cleanup()

    def test_build_text_default_parent_metadata_and_prompt(self):
        spec = roles.compile_role(self.ctx, 'build', 'Fix login copy', {'extra':['--draft'], 'runtime':'stub'})
        self.assertEqual(spec.role,'lane')
        self.assertEqual(spec.parent,'planner')
        self.assertEqual(spec.tags['owner'],'planner')
        self.assertTrue(spec.worktree['flags']['draft'])
        self.assertEqual(spec.worktree['ref'],'Fix login copy')
        self.assertIn('Fix login copy',Path(spec.prompt_file).read_text())
        self.assertIn('SUMMARY:',spec.brief)
        self.assertEqual(spec.host,'auto')
        self.assertEqual(spec.on_move,'restart')
        self.assertEqual(spec.runtime,'stub')
        self.assertEqual(spec.worktree['branch'],'airship/build-Fix-login-copy')

    def test_resolver_cannot_replace_calling_unit_parent(self):
        for role in ('orchestrator', 'lane', 'agent', None):
            with self.subTest(role=role):
                caller = Caller(kind='unit', unit='caller', role=role) if role else Caller()
                self.ctx.set('caller', caller)
                with mock.patch('airship.framework.exec.call', return_value={'parent': 'other'}):
                    spec = roles.compile_role(self.ctx, 'gate', None, {})
                self.assertEqual(spec.parent, caller.unit)

    def test_numeric_build_and_resolve_hook_metadata(self):
        reply = {'vars':{'title':'Task title'},'weight':'light','cwd':{'branch':'fix-login'},'needs':{'host_tags':['test']}}
        with mock.patch('airship.framework.exec.call', return_value=reply) as hook:
            spec = roles.compile_role(self.ctx,'build','42',{'weight':'heavy','set':['slice.max_lines=500']})
        self.assertEqual(spec.weight,'heavy')
        self.assertEqual(spec.worktree['needs'],{'host_tags':['test']})
        self.assertEqual(spec.settings['slice.max_lines'],500)
        self.assertIn('Task title',Path(spec.prompt_file).read_text())
        self.assertEqual(hook.call_args.args[2],'role.resolve')

    def test_gate_flags_counter_runtime_none_and_dry_run(self):
        with mock.patch('airship.framework.exec.call',return_value={}):
            one = roles.compile_role(self.ctx,'gate',None,{'extra':['--prs','1,2']})
            two = roles.compile_role(self.ctx,'gate',None,{'extra':['--prs=3,4']})
            self.ctx.dry_run = True
            three = roles.compile_role(self.ctx,'gate',None,{})
        self.assertEqual(one.worktree['flags']['prs'],['1','2'])
        self.assertEqual((one.name,two.name),('gate-1','gate-2'))
        self.assertIsNone(one.runtime)
        self.assertTrue(one.run.endswith('gate.py'))
        self.assertFalse(paths.unit_state(three.name).exists())

    def test_role_flag_validation_ref_validation_and_refusal(self):
        cases=[('missing',None,{}),('review','abc',{}),('review',None,{}),('gate','42',{}),
               ('build','task',{'extra':['--typo']}),('build','task',{'extra':['--draft=maybe']}),
               ('gate',None,{'extra':['--prs']}),('build','task',{'set':['merge.mode=bad']})]
        for role,ref,flags in cases:
            with self.subTest(role=role,ref=ref), self.assertRaises(errors.AirshipError):
                roles.compile_role(self.ctx,role,ref,flags)
        with mock.patch('airship.framework.exec.call', return_value={'refuse':{'code':'forge_closed','message':'maintenance'}}):
            with self.assertRaises(errors.AirshipError) as cm:
                roles.compile_role(self.ctx,'build','42',{})
        self.assertEqual(cm.exception.code,'role_refused')
        self.assertEqual(cm.exception.details['framework_code'],'forge_closed')

    def test_none_and_broken_errors_differ(self):
        for fw,code,exit_ in [(loader.load({'framework':'none'}),'role_not_found',4),
                              (loader.load({'framework':'missing'}),'framework_missing',14)]:
            self.ctx.set('fw',fw)
            with self.assertRaises(errors.AirshipError) as cm:
                roles.compile_role(self.ctx,'build','42',{})
            self.assertEqual((cm.exception.code,cm.exception.exit_code),(code,exit_))
        self.assertEqual(tiers.effort_for(loader.load({}),'balanced','stub'),None)
        with self.assertRaises(errors.AirshipError):
            tiers.effort_for(loader.load({'framework':'none'}),'balanced','stub')

    def test_lane_handler_calls_injected_core_service(self):
        self.ctx._start_unit = mock.Mock(return_value={'unit':{'name':'build-task'}})
        spec,ns=main.parse(['lane','build','task','--runtime','stub'])
        result = roles.cmd_lane(self.ctx,ns)
        self.assertEqual(result['unit']['name'],'build-task')
        self.ctx._start_unit.assert_called_once()
        with mock.patch('airship.framework.exec.call',return_value={}):
            _,ns=main.parse(['lane','gate','--prs','1,2'])
            roles.cmd_lane(self.ctx,ns)
        self.assertEqual(self.ctx._start_unit.call_args.args[0].worktree['flags']['prs'],['1','2'])


class TestTemplates(unittest.TestCase):
    def test_nested_blocks_flat_keys_each_and_values(self):
        self.assertEqual(render.render('{{#if yes}}{{#each items}}{{this.x}}:{{settings.merge.mode}};{{/each}}{{else}}no{{/if}}',
           {'yes':True,'items':[{'x':1},{'x':2}],'settings':{'merge.mode':'ask'}}),'1:ask;2:ask;')
        self.assertEqual(render.render('{{#unless yes}}off{{else}}on{{/unless}} {{null}} {{flag}} {{list}}',
           {'yes':False,'null':None,'flag':True,'list':['a','b']}),'off  true a, b')

    def test_bad_tags_unknown_variables_and_nonlist_each(self):
        for template in ('{{missing}}','{{#if x}}','{{/if}}','{{#each x}}x{{/each}}','{{x + y}}','{{#unknown x}}'):
            with self.subTest(template=template), self.assertRaises(errors.AirshipError):
                render.render(template,{'x':1,'y':2})
