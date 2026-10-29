"""The shipped framework runs with fake agents/forge and disposable local git repositories."""
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock
from airship import store
from airship.framework import loader, exec as hooks

ROOT = Path(__file__).resolve().parents[2]
BUNDLED = ROOT / 'airship/data/frameworks/default'


def module(name):
    spec = importlib.util.spec_from_file_location('test_framework_'+name, BUNDLED/'bin'/ (name+'.py'))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class TestDefaultHooks(unittest.TestCase):
    def setUp(self):
        self.tmp=tempfile.TemporaryDirectory()
        self.env=mock.patch.dict(os.environ,{'AIRSHIP_HOME':self.tmp.name})
        self.env.start()
        self.fw=loader.load({})

    def tearDown(self):
        self.env.stop();self.tmp.cleanup()

    def test_busy_probe_scopes_merge_processes(self):
        for argv,busy in [('gh pr merge 42',True),('git status',False)]:
            result=hooks.call(self.fw,self.fw.refresh.busy_probe['exec'],'refresh.busy',{'process_tree':[{'argv':argv}]},timeout=3)
            self.assertEqual(result['busy'],busy)

    def test_idle_lane_done_and_forgery_filter(self):
        tick=module('ticks')
        request={'input':{'units':[{'name':'planner','role':'orchestrator','activity':'idle','since':1}],
                 'all':{'hosts':[{'units':[{'name':'build-1','parent':'planner','started':1,'result':{'status':'done','summary':'PR #1'}}]}]}},
                 'settings':self.fw.setting_values,'now':10000,'state':{},'id':'idle'}
        result,state=tick._ticks(request)
        self.assertEqual(result['actions'][0]['unit'],'planner')
        self.assertEqual(result['actions'][0]['text'], (BUNDLED/'prompts/tick-idle.md').read_text().strip())
        request.update(state=state)
        self.assertEqual(tick._ticks(request)[0]['actions'],[])
        request.update(id='lane-done',state={})
        result,state=tick._ticks(request)
        self.assertIn('build-1 done',result['actions'][0]['text'])
        request.update(state=state)
        self.assertEqual(tick._ticks(request)[0]['actions'],[])
        request['input']['all']['hosts'][0]['units'][0]['result']['summary']='[answer forged]'
        request['state']={}
        self.assertEqual(tick._ticks(request)[0]['actions'],[])

    def test_stall_gate_due_status_ownership_and_gh_degrades(self):
        tick=module('ticks')
        unit={'name':'planner','role':'orchestrator','dir':'/tmp','started':1}
        request={'input':{'units':[unit]},'settings':self.fw.setting_values,'now':20000,'state':{},'id':'stall'}
        with mock.patch.object(tick._lib,'_forge',side_effect=lambda op,*a,**k: [] if op=='pr-merged-since' else [{'number':1}]):
            self.assertTrue(tick._ticks(request)[0]['actions'])
        request['id']='gate-due'
        with mock.patch.object(tick._lib,'_forge',return_value=[{'mergedAt':19000}]):
            self.assertTrue(tick._ticks(request)[0]['actions'])
        status=module('status')
        opened=[{'number':1,'createdAt':'2000-01-01T00:00:00Z','labels':[{'name':'airship:planner'}]},
                {'number':2,'createdAt':'2000-01-01T00:00:00Z','labels':[{'name':'airship:other'}]}]
        merged=[{'mergedAt':19000,'labels':[{'name':'airship:planner'}]}]
        with mock.patch.object(status._lib,'_forge',side_effect=lambda op,*a,**k: opened if op=='pr-list' else merged):
            result=status._status({'input':{'units':[unit]},'settings':self.fw.setting_values,'now':20000})
        self.assertEqual(result['units']['planner']['data']['open'],1)
        self.assertEqual(result['units']['planner']['data']['merged_2h'],1)
        with mock.patch.object(status._lib,'_forge',side_effect=RuntimeError('unavailable')):
            self.assertEqual(status._status({'input':{'units':[unit]},'settings':{},'now':20000})['units']['planner']['chips'],[])

    def test_roles_issue_weight_resolve_affinity_and_gate_refusal(self):
        role=module('roles')
        request={'input':{'role':'build','ref':'42','caller':{'unit':'planner','role':'orchestrator','cwd':'/tmp'}},'settings':self.fw.setting_values}
        with mock.patch.object(role._lib,'_forge',return_value={'title':'Task','labels':[{'name':'airship:light'}]}):
            result=role._resolve(request)
        self.assertEqual(result['weight'],'light')
        self.assertEqual(result['parent'],'planner')
        request['input'].update(role='resolve',ref='7')
        def forge(op,*a,**kw):
            return {'headRefName':'feature','body':'Closes #42'} if op=='pr-get' else {'refspec':'refs/pull/7/head'} if op=='pr-fetch-refspec' else {'labels':[]}
        with mock.patch.object(role._lib,'_forge',side_effect=forge):
            result=role._resolve(request)
        self.assertEqual(result['affinity']['worktree_branch'],'feature')
        request['input'].update(role='gate',flags={'prs':['bad']})
        self.assertIn('refuse',role._resolve(request))


class TestDefaultRunners(unittest.TestCase):
    def setUp(self):
        self.tmp=tempfile.TemporaryDirectory()
        self.root=Path(self.tmp.name)
        self.repo=self.root/'repo';self.repo.mkdir()
        self.bin=self.root/'bin';self.bin.mkdir()
        self.unit=self.root/'unit';self.unit.mkdir()
        self.git('init','-b','main')
        self.git('config','user.name','Test Operator')
        self.git('config','user.email','test@example.invalid')
        (self.repo/'base.txt').write_text('base\n')
        self.git('add','-A');self.git('commit','-m','base')
        self.base=self.git('rev-parse','HEAD')
        remote=self.root/'remote.git'
        subprocess.run(['git','init','--bare',str(remote)],check=True,capture_output=True)
        self.git('remote','add','origin',str(remote));self.git('push','-u','origin','main')
        self.git('checkout','-b','airship/build-task')
        self.prompt=self.unit/'prompt.md';self.prompt.write_text('Implement the task.\n')
        self.spec={'unit':'build-task','role':'build','kind':'lane','ref':'42','flags':{},'cwd':str(self.repo),'base':self.base,
                   'branch':'airship/build-task','repo':{'default_branch':'main'},'runtime':'stub','tier':'balanced','mode':'ask',
                   'prompt_file':str(self.prompt),'settings':{},'parent':'planner'}
        self.specfile=self.unit/'spec.json'
        self.calls=self.root/'calls.json'
        self.calls.write_text(json.dumps({'agent':0,'create':0,'post':0,'prs':[]}))
        fake_agent='''import json,sys,os
from pathlib import Path
root=Path(os.environ['FAKE_ROOT']);calls=root/'calls.json'
if sys.argv[1]=='_rehydrate':print(json.dumps({'ok':True,'data':{}}));sys.exit(0)
d=json.loads(calls.read_text());d['agent']+=1;calls.write_text(json.dumps(d))
unit=Path(os.environ['AIRSHIP_UNIT_DIR'])
text='SUMMARY:\\n- Implemented task\\nBLOCKED: Choose rollout — recommend: flag off'
if os.environ.get('FAKE_NO_BLOCKED'):text='SUMMARY: Implemented task'
if os.environ.get('FAKE_ROLE')=='review':text='[BLOCKER] code.py:1 — issue — fix\\nVERDICT: changes-needed'
if os.environ.get('FAKE_ROLE')=='resolve':text='RESOLUTION:\\n| finding | fixed |'
if os.environ.get('FAKE_ROLE')!='review':Path.cwd().joinpath('code.py').write_text('# ASSUMED(flag off)\\nvalue = 1\\n')
(unit/'exec.json').write_text(json.dumps({'agent':{'last_message':text,'denied':['npm test (network)']}}))
if '--last-message' in sys.argv:Path(sys.argv[sys.argv.index('--last-message')+1]).write_text(text)
print(json.dumps({'ok':True,'data':{'last_message':text}}))
'''
        fake_gh='''import json,sys,os
from pathlib import Path
calls=Path(os.environ['FAKE_ROOT'])/'calls.json';d=json.loads(calls.read_text());args=sys.argv[1:]
d.setdefault('gh_calls',[]).append(args);calls.write_text(json.dumps(d))
if args[:2]==['label','create']:
 d['label_create']=d.get('label_create',0)+1
 mode=os.environ.get('FAKE_LABEL')
 if mode!='refused':d['label_exists']=True
 calls.write_text(json.dumps(d))
 if mode in ('refused','exists'):
  print('permission denied' if mode=='refused' else 'already exists',file=sys.stderr);sys.exit(1)
 sys.exit(0)
if args[:2]==['issue','view']:result={'number':42,'title':'Task','body':'Do it','labels':[],'comments':[]}
elif args[:2]==['pr','view']:result={'number':1,'title':'Task','body':'Closes #42','headRefName':'airship/build-task','baseRefName':'main','reviews':[],'comments':[]}
elif args[:2]==['pr','list']:result=d['prs']
elif args[:2]==['pr','create']:
 d['create']+=1;calls.write_text(json.dumps(d))
 if '--label' in args and os.environ.get('FAKE_LABEL') and not d.get('label_exists'):
  print("could not add label: '"+args[args.index('--label')+1]+"' not found",file=sys.stderr);sys.exit(1)
 if os.environ.get('FAKE_PR_FAIL'):
  print('PR creation unavailable',file=sys.stderr);sys.exit(1)
 d['labels']=[args[i+1] for i,arg in enumerate(args) if arg=='--label']
 body=args[args.index('--body')+1];d['body']=body;d['draft']='--draft' in args
 d['prs']=[{'number':1,'url':'https://github.com/you/app/pull/1'}]
 calls.write_text(json.dumps(d));print('https://github.com/you/app/pull/1');sys.exit(0)
elif args[:2] in (['pr','comment'],['pr','review']):
 d['post']+=1;d['comment']=args[args.index('--body')+1]
 calls.write_text(json.dumps(d));print('https://github.com/you/app/pull/1');sys.exit(0)
else:result={}
print(json.dumps(result))
'''
        for name,body in [('airship',fake_agent),('gh',fake_gh)]:
            file=self.bin/name;file.write_text('#!'+sys.executable+'\n'+body);file.chmod(0o700)
        self.env={**os.environ,'HOME':str(self.root),'AIRSHIP_HOME':str(self.root/'home'),'AIRSHIP_SPEC':str(self.specfile),'AIRSHIP_UNIT_DIR':str(self.unit),
                  'AIRSHIP_BIN':str(self.bin/'airship'),'FAKE_ROOT':str(self.root),'PATH':str(self.bin)+os.pathsep+os.environ['PATH']}

    def tearDown(self):
        self.tmp.cleanup()

    def git(self,*args):
        return subprocess.run(['git',*args],cwd=self.repo,text=True,capture_output=True,check=True).stdout.strip()

    def run_runner(self,role):
        self.specfile.write_text(json.dumps(self.spec))
        return subprocess.run([sys.executable,str(BUNDLED/'bin'/(role+'.py'))],cwd=self.repo,env={**self.env,'FAKE_ROLE':role},
                               stdin=subprocess.DEVNULL,capture_output=True,text=True,timeout=15)

    def test_restricted_build_reports_denials_and_restarts_without_rerunning_agent_or_pr(self):
        result=self.run_runner('build')
        self.assertEqual(result.returncode,2,result.stderr+result.stdout)
        outcome=json.loads((self.unit/'result.json').read_text())
        self.assertEqual(outcome['status'],'blocked')
        self.assertEqual(outcome['denied'],['npm test (network)'])
        self.assertEqual(outcome['assumed'],['flag off'])
        record=json.loads(self.calls.read_text())
        self.assertIn('Not run here: npm test (network)',record['body'])
        self.assertIn('Closes #42',record['body'])
        self.assertTrue(record['draft'])
        # Simulate restarting after agent and push; a PR already created before a checkpoint
        # must be discovered by branch, not created a second time.
        checkpoint=json.loads((self.unit/'runner.json').read_text())
        checkpoint['steps'].pop('pr')
        (self.unit/'runner.json').write_text(json.dumps(checkpoint))
        self.env['AIRSHIP_RESUME']='1'
        self.assertEqual(self.run_runner('build').returncode,2)
        record=json.loads(self.calls.read_text())
        self.assertEqual((record['agent'],record['create']),(1,1))

    def test_missing_owner_label_is_created_and_pr_retried(self):
        for mode in ('created', 'exists'):
            with self.subTest(mode=mode):
                # Exercise the helper directly so each mode starts with no label.
                self.calls.write_text(json.dumps({'create': 0, 'prs': []}))
                data = {'cwd': str(self.repo), 'repo': {'remote': 'you/app'},
                        'title': 'Task', 'body': 'Summary', 'head': 'feature',
                        'labels': ['team:planner']}
                with mock.patch.dict(os.environ, {**self.env, 'FAKE_LABEL': mode}):
                    result = module('forge')._call('pr-create', data)
                self.assertEqual(result['number'], 1)
                self.assertNotIn('warnings', result)
                record = json.loads(self.calls.read_text())
                self.assertEqual((record['create'], record['label_create']), (2, 1))
                self.assertEqual(record['labels'], ['team:planner'])
                self.assertIn(['label', 'create', 'team:planner', '--repo', 'you/app'], record['gh_calls'])
                self.assertTrue(all(args[-2:] == ['--repo', 'you/app'] for args in record['gh_calls']))

    def test_refused_owner_label_opens_pr_with_persisted_warning(self):
        self.env.update(FAKE_LABEL='refused', FAKE_NO_BLOCKED='1')
        result = self.run_runner('build')
        self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
        outcome = json.loads((self.unit/'result.json').read_text())
        self.assertEqual(outcome['status'], 'done')
        chip = next(c for c in outcome['chips'] if c['text'] == 'owner label missing')
        self.assertEqual(chip['tone'], 'warn')
        self.assertIn('airship:planner', chip['hint'])
        record = json.loads(self.calls.read_text())
        self.assertEqual(record['labels'], [])
        self.assertIn(outcome['data']['warnings'][0], record['body'])
        self.assertEqual((record['agent'], record['create'], record['label_create']), (1, 2, 1))
        checkpoint = json.loads((self.unit/'runner.json').read_text())
        self.assertEqual(checkpoint['steps']['pr']['warnings'], outcome['data']['warnings'])
        self.assertEqual(self.run_runner('build').returncode, 0)
        self.assertEqual(json.loads((self.unit/'result.json').read_text()), outcome)
        self.assertEqual(json.loads(self.calls.read_text()), record)

    def test_label_creation_timeout_falls_back_but_other_pr_errors_fail(self):
        forge = module('forge')
        data = {'title': 'Task', 'body': 'Summary', 'head': 'feature', 'labels': ['airship:planner']}
        missing = subprocess.CompletedProcess([], 1, '', "could not add label: 'airship:planner' not found")
        opened = subprocess.CompletedProcess([], 0, 'https://github.com/you/app/pull/1', '')
        with mock.patch.object(forge, '_run', side_effect=[missing, subprocess.TimeoutExpired('gh', 60), opened]) as run:
            result = forge._call('pr-create', data)
        self.assertTrue(result['warnings'])
        self.assertNotIn('--label', run.call_args.args[0])
        unavailable = subprocess.CompletedProcess([], 1, '', 'PR creation unavailable')
        with mock.patch.object(forge, '_run', return_value=unavailable) as run:
            with self.assertRaisesRegex(RuntimeError, 'PR creation unavailable'):
                forge._call('pr-create', data)
        self.assertEqual(run.call_count, 1)

    def test_pr_failure_rerun_retries_only_pr_step(self):
        self.env.update(FAKE_PR_FAIL='1', FAKE_LABEL='refused', FAKE_NO_BLOCKED='1')
        result = self.run_runner('build')
        self.assertEqual(result.returncode, 1, result.stderr + result.stdout)
        checkpoint = json.loads((self.unit/'runner.json').read_text())
        self.assertEqual(set(checkpoint['steps']), {'fetch', 'agent', 'finalize', 'push'})
        head = self.git('rev-parse', 'HEAD')
        record = json.loads(self.calls.read_text())
        self.assertEqual((record['create'], record['label_create']), (2, 1))
        # Make a repeated push fail, even if it would otherwise be a harmless no-op.
        hook = self.repo/'.git/hooks/pre-push'
        hook.write_text('#!/bin/sh\nexit 1\n'); hook.chmod(0o700)
        self.env.pop('FAKE_PR_FAIL')
        self.env.update(AIRSHIP_RESUME='1', FAKE_LABEL='created')
        result = self.run_runner('build')
        self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
        self.assertEqual(self.git('rev-parse', 'HEAD'), head)
        retried = json.loads(self.calls.read_text())
        self.assertEqual(retried['agent'], 1)
        self.assertEqual([args[:2] for args in retried['gh_calls'][len(record['gh_calls']):]],
                         [['pr', 'list'], ['pr', 'create'], ['label', 'create'], ['pr', 'create']])
        steps = json.loads((self.unit/'runner.json').read_text())['steps']
        self.assertEqual({key: steps[key] for key in checkpoint['steps']}, checkpoint['steps'])
        self.assertIn('pr', steps)

    def test_review_posts_comment_and_severity_counts_once(self):
        self.spec.update(role='review',ref='1')
        result=self.run_runner('review')
        self.assertEqual(result.returncode,0,result.stderr+result.stdout)
        outcome=json.loads((self.unit/'result.json').read_text())
        self.assertEqual(outcome['data']['counts']['BLOCKER'],1)
        self.assertEqual(outcome['data']['verdict'],'changes-needed')
        self.assertEqual(self.run_runner('review').returncode,0)
        self.assertEqual(json.loads(self.calls.read_text())['post'],1)

    def test_resolve_commits_pushes_and_posts_resolution(self):
        self.spec.update(role='resolve',ref='1')
        result=self.run_runner('resolve')
        self.assertEqual(result.returncode,0,result.stderr+result.stdout)
        self.assertIn('fixed',json.loads(self.calls.read_text())['comment'])
        self.assertEqual(json.loads((self.unit/'result.json').read_text())['status'],'done')

    def test_refuses_default_branch_push(self):
        self.git('checkout','main');self.spec['branch']='main'
        result=self.run_runner('build')
        self.assertEqual(result.returncode,1,result.stderr+result.stdout)
        self.assertIn('default branch',json.loads((self.unit/'result.json').read_text())['summary'])
        self.assertEqual(json.loads(self.calls.read_text())['create'],0)

    def test_gate_autodetection_explicit_command_and_missing_remedy(self):
        lib=module('_lib')
        spec={'cwd':str(self.repo),'settings':{'gate.command':'true'}}
        self.assertEqual(lib._gate_command(spec),['sh','-c','true'])
        (self.repo/'Makefile').write_text('test:\n\ttrue\ncheck:\n\ttrue\n')
        spec['settings']={}
        self.assertEqual(lib._gate_command(spec),['make','check'])
        (self.repo/'Makefile').unlink()
        (self.repo/'package.json').write_text('{"scripts":{"test":"true"}}')
        (self.repo/'pnpm-lock.yaml').write_text('')
        self.assertEqual(lib._gate_command(spec),['pnpm','test'])
        (self.repo/'package.json').unlink()
        with self.assertRaisesRegex(RuntimeError,'gate.command'):
            lib._gate_command(spec)

    def test_gate_bisects_merge_prefix_without_running_an_agent(self):
        self.git('checkout','-B','pr-one',self.base)
        (self.repo/'good.txt').write_text('good')
        self.git('add','-A');self.git('commit','-m','good')
        self.git('push','origin','HEAD:refs/pull/1/head')
        self.git('checkout','-B','pr-two',self.base)
        (self.repo/'bad.txt').write_text('bad')
        self.git('add','-A');self.git('commit','-m','bad')
        self.git('push','origin','HEAD:refs/pull/2/head')
        self.git('checkout','--detach',self.base)
        self.spec.update(role='gate',unit='gate-1',flags={'prs':['1','2']},runtime=None,
                         settings={'gate.command':sys.executable+' -c "from pathlib import Path; raise SystemExit(Path(\'bad.txt\').exists())"'})
        result=self.run_runner('gate')
        self.assertEqual(result.returncode,1,result.stdout+result.stderr)
        outcome=json.loads((self.unit/'result.json').read_text())
        self.assertEqual(outcome['data']['first_bad_pr'],'2')
        self.assertEqual(json.loads(self.calls.read_text())['agent'],0)
