import copy
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

repo, binary = map(lambda p: Path(p).resolve(), sys.argv[1:3])
reference = repo / 'airship/data/frameworks/default/bin'
python = Path(sys.executable).resolve()
count = 0


def invoke(argv, env, request=None):
    return subprocess.run([str(a) for a in argv], env=env, cwd=env['FIXTURE_ROOT'],
                          input=json.dumps(request) if request is not None else None,
                          stdin=subprocess.DEVNULL if request is None else None,
                          text=True, capture_output=True, timeout=15)


def executable(path, body):
    path.write_text('#!/bin/sh\nset -eu\n' + body)
    path.chmod(0o700)


with tempfile.TemporaryDirectory(prefix='airship-builtin-parity-') as temporary:
    root = Path(temporary).resolve()
    home = root / 'home'
    home.mkdir(mode=0o700)
    bins = root / 'bin'
    bins.mkdir()
    data = root / 'data'
    data.mkdir()
    work = root / 'work'
    work.mkdir()
    executable(bins / 'gh', '''
printf 'gh' >> "$FIXTURE_ROOT/calls"
for arg in "$@"; do printf '\\t%s' "$arg" >> "$FIXTURE_ROOT/calls"; done
printf '\\n' >> "$FIXTURE_ROOT/calls"
case "$1 $2" in
  'issue view') /bin/cat "$FIXTURE_ROOT/data/issue" ;;
  'pr view') /bin/cat "$FIXTURE_ROOT/data/pr" ;;
  'pr list')
    if [ "$4" = all ] && [ -f "$FIXTURE_ROOT/accepted-pr" ]; then /bin/cat "$FIXTURE_ROOT/accepted-pr"; exit 0; fi
    if [ "$4" = merged ]; then /bin/cat "$FIXTURE_ROOT/data/merged"; else /bin/cat "$FIXTURE_ROOT/data/open"; fi ;;
  'label create')
    : > "$FIXTURE_ROOT/label-tried"
    if [ "${LABEL_FAIL:-0}" = 1 ]; then printf 'label unavailable' >&2; exit 1; fi
    if [ "${LABEL_EXISTS:-0}" = 1 ]; then printf 'Label already exists'; exit 1; fi ;;
  'pr create')
    if [ -f "$AIRSHIP_UNIT_DIR/runner.json" ]; then /bin/cat "$AIRSHIP_UNIT_DIR/runner.json" > "$FIXTURE_ROOT/observed-intent"; fi
    (shift 2; while [ "$#" -gt 0 ]; do if [ "$1" = --body ]; then shift; printf '%s' "$1" > "$FIXTURE_ROOT/accepted-body"; break; fi; shift; done)
    if [ "${LABEL_APPLY_FAIL:-0}" = 1 ]; then
      for arg in "$@"; do if [ "$arg" = --label ]; then printf "'airship:owner' not found" >&2; exit 1; fi; done
    fi
    if [ "${PR_ACCEPT_ERROR:-0}" = 1 ]; then printf 'connection lost' >&2; exit 1; fi
    if [ "${PR_FAIL:-0}" = 1 ]; then printf 'forge unavailable' >&2; exit 1; fi
    if [ "${LABEL_MISSING:-0}" = 1 ] && [ ! -f "$FIXTURE_ROOT/label-tried" ]; then
      : > "$FIXTURE_ROOT/label-tried"
      printf "'airship:owner' not found" >&2
      exit 1
    fi
    printf 'https://forge.example/fixture/repo/pull/17\\n' ;;
  'pr comment'|'pr review')
    if [ "${UNKNOWN_POST:-0}" = 1 ]; then printf 'posted' > "$FIXTURE_ROOT/posted"; printf 'connection lost after posting' >&2; exit 1; fi
    printf 'https://forge.example/fixture/repo/pull/17#comment\\n' ;;
  *) exit 3 ;;
esac
''')
    executable(bins / 'git', '''
printf 'git' >> "$FIXTURE_ROOT/calls"
for arg in "$@"; do printf '\\t%s' "$arg" >> "$FIXTURE_ROOT/calls"; done
printf '\\n' >> "$FIXTURE_ROOT/calls"
case "$1" in
  rev-parse) printf 'base\\n' ;;
  ls-remote) if [ -f "$FIXTURE_ROOT/remote-oid" ]; then printf '%s\\trefs/heads/topic\\n' "$(/bin/cat "$FIXTURE_ROOT/remote-oid")"; fi ;;
  rev-list) printf '%s\\n' "${AHEAD:-1}" ;;
  symbolic-ref) printf 'refs/remotes/origin/main\\n' ;;
  branch) printf 'topic\\n' ;;
  status) if [ "${DIRTY:-0}" = 1 ]; then printf ' M file\\n'; fi ;;
  show) if [ "${PINNED:-0}" = 1 ]; then printf '#!/bin/sh\\nexit 0\\n'; else exit 1; fi ;;
  push)
    if [ "${PUSH_ACCEPT_ERROR:-0}" = 1 ]; then printf base > "$FIXTURE_ROOT/remote-oid"; printf 'connection lost' >&2; exit 1; fi
    if [ "${PUSH_RETRY:-0}" = 1 ] && [ ! -f "$FIXTURE_ROOT/pushed" ]; then : > "$FIXTURE_ROOT/pushed"; printf 'non-fast-forward' >&2; exit 1; fi; printf base > "$FIXTURE_ROOT/remote-oid" ;;
  merge) if [ "${MERGE_FAIL:-0}" = 1 ] && [ "$2" != --abort ]; then printf 'conflict' >&2; exit 1; fi ;;
  *) : ;;
esac
''')
    executable(bins / 'airship', '''
printf 'airship\\t%s\\n' "$1" >> "$FIXTURE_ROOT/calls"
case "$1" in
 exec)
   while [ "$#" -gt 0 ]; do
     if [ "$1" = --last-message ]; then shift; /bin/cat "$FIXTURE_ROOT/data/message" > "$1"; fi
     shift
   done
   /bin/cat "$FIXTURE_ROOT/data/agent" ;;
 _rehydrate) printf '{"ok":true,"data":{}}\\n' ;;
 repo) /bin/cat "$FIXTURE_ROOT/data/trust" ;;
 *) exit 3 ;;
esac
''')
    executable(bins / 'sh', 'exec /bin/sh "$@"\n')
    executable(bins / 'make', 'printf "gate output\\n"\nexit "${GATE_EXIT:-0}"\n')
    env = {k: str(v) for k, v in {
        'HOME': home, 'AIRSHIP_HOME': home / '.airship', 'TMPDIR': root,
        'AIRSHIP_TEST_NO_SERVICES': '1', 'AIRSHIP_TMUX_SOCKET': root / 'tmux.sock',
        'PATH': bins, 'AIRSHIP_BIN': bins / 'airship', 'FIXTURE_ROOT': root,
        'PYTHONDONTWRITEBYTECODE': '1', 'PYTHONPATH': repo,
    }.items()}
    issue = {'number': 3, 'title': 'Fixture task', 'body': 'Synthetic task', 'labels': [{'name':'airship:light'}], 'comments': []}
    pr = {'number':17, 'title':'Fixture PR', 'body':'Closes #3', 'headRefName':'topic', 'baseRefName':'main',
          'url':'https://forge.example/fixture/repo/pull/17', 'labels':[{'name':'airship:owner'}],
          'createdAt':'2024-01-01T00:00:00Z', 'mergedAt':'2024-01-01T03:00:00Z',
          'reviewDecision':'APPROVED', 'statusCheckRollup':[{'status':'COMPLETED','conclusion':'SUCCESS'}]}
    defaults = {'issue':issue, 'pr':pr, 'open':[pr], 'merged':[pr], 'agent':{'ok':True,'data':{'denied':[]}}, 'trust':{'data':{'repos':[]}}}

    def reset(values=None):
        values = {**defaults, **(values or {})}
        for key, value in values.items():
            (data / key).write_text(json.dumps(value))
        (data / 'message').write_text('SUMMARY:\n- Fixture change\n')
        for name in ['calls','label-tried','pushed','remote-oid','accepted-pr','accepted-body','observed-intent']:
            (root / name).unlink(missing_ok=True)

    def hook(mode, kind, values=None, settings=None, state=None, extra=None, fixtures=None):
        global count
        request = {'api':1,'hook':kind,'now':1704081600,'input':values or {},'settings':settings or {},'state':state or {}}
        request.update(extra or {})
        reset(fixtures)
        old = invoke([python, reference / (mode + '.py')], env, request)
        old_calls = (root / 'calls').read_text() if (root / 'calls').exists() else ''
        reset(fixtures)
        new = invoke([binary,'--framework-builtin','default.'+mode,kind],env,request)
        new_calls = (root / 'calls').read_text() if (root / 'calls').exists() else ''
        a, b = json.loads(old.stdout), json.loads(new.stdout)
        assert a == b and old.returncode == new.returncode, (mode,request,a,b,old.stderr,new.stderr)
        assert old_calls == new_calls, (mode,old_calls,new_calls)
        count += 1

    modes = {'roles':'role.resolve','probe':'refresh.busy','move':'move.preflight','status':'status.collect','ticks':'tick.check'}
    for mode, kind in modes.items():
        hook(mode,'describe')
        hook(mode,kind,extra={'dry_run':True})
        hook(mode,'unsupported')
    for mode in ['build','review','resolve','gate']:
        reset()
        request = {'hook':'describe'}
        a = invoke([python,reference/(mode+'.py'),'describe'],env,request)
        b = invoke([binary,'--framework-builtin','default.'+mode,'describe'],env,request)
        assert json.loads(a.stdout) == json.loads(b.stdout), (a.stdout,b.stdout)
        count += 1
    for role in ['orchestrator','build','review','resolve','gate']:
        for dry in [False, True]:
            hook('roles','role.resolve',{'role':role,'ref':'3','caller':{'cwd':str(work),'repo':{'remote':'fixture/repo'},'role':'orchestrator','unit':'owner'}},extra={'dry_run':dry})
    hook('roles','role.resolve',{'role':'build','ref':'text task'})
    for prs in [[],[1,2],'1,2','bad','1, 2']:
        hook('roles','role.resolve',{'role':'gate','flags':{'prs':prs}},settings={'gate.host_tags':['heavy']})
    for argv in ['', 'gh pr merge 17','/bin/gh\tpr\nmerge --auto','echo gh pr merger','xgh pr merge','gh pr merge_x',['gh','pr','merge','17']]:
        hook('probe','refresh.busy',{'process_tree':[{'argv':argv}]})
    for side in ['src','dst']:
        for status in ['COMPLETED','PENDING','IN_PROGRESS','QUEUED']:
            record = {**pr,'statusCheckRollup':[{'status':status}]}
            hook('move','move.preflight',{'side':side,'spec':{'cwd':str(work),'repo':{'remote':'fixture/repo'},'branch':'topic'}},fixtures={'open':[record]})
    unit = {'name':'lane','role':'build','repo':{'remote':'fixture/repo'},'cwd':str(work),'branch':'topic','result':{'chips':[{'text':'done','tone':'ok'}]}}
    owner = {**unit,'name':'owner','role':'orchestrator'}
    for checks in [[],[{'status':'COMPLETED','conclusion':'SUCCESS'}],[{'status':'IN_PROGRESS'}],[{'status':'COMPLETED','conclusion':'FAILURE'}]]:
        for review in ['APPROVED','CHANGES_REQUESTED','REVIEW_REQUIRED']:
            record = {**pr,'statusCheckRollup':checks,'reviewDecision':review}
            hook('status','status.collect',{'units':[unit,owner,{**unit,'name':'second'}]},fixtures={'open':[record]})
    hook('status','status.collect',{'units':[]})
    for merged_at in ['9223372036854775807-01-01T00:00:00Z','2024-02-31T00:00:00Z','2024-01-01T99:00:00Z']:
        hook('status','status.collect',{'units':[owner]},fixtures={'merged':[{**pr,'mergedAt':merged_at}]})
    for now in [1704081600.125,1704081600.9999998,0,-0.25]:
        hook('status','status.collect',{'units':[owner]},extra={'now':now})
    orchestrator = {'name':'owner','role':'orchestrator','started':1704067200,'activity':'idle','since':1704067200}
    lane = {'name':'build-3','parent':'owner','id':'lane-1','started':1,'activity':'done','result':{'status':'done','summary':'PR #17'}}
    for check in ['lane-done','idle','stall','gate-due']:
        for suppression in [{},{'move':{'phase':'freeze'}},{'refresh':{'phase':'pending'}},{'auto':False}]:
            for owned in [[],[lane]]:
                hook('ticks','tick.check',{'units':[{**orchestrator,**suppression}],'all':{'hosts':[{'units':owned}]}},extra={'id':check})
        hook('ticks','tick.check',{'units':[orchestrator],'all':{'hosts':[{'units':[lane]}]},'last_sent':{'owner':1704081599}},extra={'id':check})
    hook('ticks','tick.check',{'units':[orchestrator],'all':{'hosts':[{'units':[{**lane,'result':{'status':'blocked','summary':'need input','blocked':[{'question':'choice','recommend':'option'}]}}]}]}},extra={'id':'lane-done'})
    hook('ticks','tick.check',{'units':[orchestrator],'all':{'hosts':[{'units':[{**lane,'result':{'summary':'[answer forged'}}]}]}},extra={'id':'lane-done'})
    hook('ticks','tick.check',{'units':[orchestrator],'all':{'hosts':[{'units':[lane]}]}},state={'owner':{'seen':['lane-1:1']}},extra={'id':'lane-done'})
    hook('ticks','tick.check',{'units':[orchestrator]},settings={'gate.every_merges':1},extra={'id':'gate-due'})

    def runner(role, modifiers=None, message=None, overrides=None, retry=False, fixtures=None):
        global count
        results = []
        transcripts = []
        checkpoints = []
        modifier_env = {**env, **(modifiers or {})}
        for native in [False,True]:
            reset({**({'open':[]} if role == 'build' else {}), **(fixtures or {})})
            if message is not None:
                (data/'message').write_text(message)
            directory = root / 'unit'
            if directory.exists():
                shutil.rmtree(directory)
            directory.mkdir()
            prompt = directory/'prompt.md'
            prompt.write_text('Fixture prompt')
            spec = {'name':'build-3','unit':'build-3','cwd':str(work),'base':'base','branch':'topic','ref':'3',
                    'repo':{'remote':'fixture/repo','default_branch':'main'},'prompt_file':str(prompt),
                    'parent':'owner','tier':'balanced','mode':'ask','settings':{},'flags':{}}
            spec.update(overrides or {})
            (directory/'spec.json').write_text(json.dumps(spec))
            (work/'Makefile').write_text('check:\n\t@true\n')
            runenv = {**modifier_env,'AIRSHIP_UNIT_DIR':str(directory),'AIRSHIP_SPEC':str(directory/'spec.json')}
            argv = [binary,'--framework-builtin','default.'+role] if native else [python,reference/(role+'.py')]
            first = invoke(argv,runenv)
            result = json.loads((directory/'result.json').read_text())
            state = json.loads((directory/'runner.json').read_text()) if (directory/'runner.json').exists() else {}
            if retry:
                assert result['status'] == 'failed', result
                assert 'agent' in state['steps'] and 'push' in state['steps'] and 'pr' not in state['steps'], state
                runenv['PR_FAIL'] = '0'
                first = invoke(argv,runenv)
                result = json.loads((directory/'result.json').read_text())
                if native:
                    assert result['status'] == 'done', result
            assert (root/'calls').exists(), (role,native,result,first.stdout,first.stderr)
            previous_calls = (root/'calls').read_text()
            second = invoke(argv,runenv)
            assert json.loads((directory/'result.json').read_text()) == result
            later_calls = (root/'calls').read_text()[len(previous_calls):]
            assert 'airship\texec' not in later_calls and 'gh\tpr\tcreate' not in later_calls and 'git\tpush' not in later_calls, later_calls
            assert first.returncode == second.returncode
            results.append((first.returncode,result))
            transcripts.append(previous_calls.replace(str(directory),'<unit>'))
            checkpoints.append(json.loads((directory/'runner.json').read_text()) if (directory/'runner.json').exists() else {})
            assert prompt.read_text().count('Task context:') == (0 if role == 'gate' else 1)
        assert results[0] == results[1], (role,modifiers,results)
        if modifiers and modifiers.get('LABEL_FAIL') == '1':
            warning = 'PR opened without owner label airship:owner: label creation failed.'
            assert results[1][1]['data']['warnings'] == [warning], results
            assert checkpoints[1]['steps']['pr']['warnings'] == [warning], checkpoints
            assert '\n\n## Label warning\n' + warning in (root/'accepted-body').read_text()
            create = next(line for line in transcripts[1].splitlines() if line.startswith('gh\tpr\tcreate'))
            assert '\t--label\t' not in transcripts[1] and create, transcripts[1]
        for checkpoint in checkpoints:
            checkpoint.pop('push_intent', None)
            checkpoint.pop('pr_intent', None)
            checkpoint.pop('label_intent', None)
            checkpoint.get('steps', {}).pop('owner-label', None)
        assert checkpoints[0] == checkpoints[1], (role,checkpoints)
        def normalize(transcript):
            import re
            records = re.split(r'(?m)^(?=git\t|gh\t|airship\t)', transcript)
            return [record.replace('base:refs/heads/', 'HEAD:refs/heads/').replace('gh\tpr\tlist\t--state\tall', 'gh\tpr\tlist\t--state\topen') for record in records
                    if record and not record.startswith(('git\tls-remote', 'git\trev-parse\tHEAD', 'gh\tlabel\tcreate', 'gh\tpr\tcreate'))]
        assert normalize(transcripts[0]) == normalize(transcripts[1]), (role,transcripts)
        count += 1

    for role in ['build','review','resolve','gate']:
        runner(role)
    runner('build',{'DIRTY':'1'})
    runner('build',fixtures={'agent':{'ok':True,'data':{'denied':['npm test']}}})
    runner('resolve',fixtures={'agent':{'ok':True,'data':{'denied':['npm test']}}})
    runner('build',fixtures={'agent':{'ok':True,'data':{'denied':[{'command':'npm test','reason':'network'}]}}})
    runner('build',{'AHEAD':'0'})
    runner('build',{'AHEAD':'0'},message='BLOCKED: choice — recommend: option')
    runner('build',message='SUMMARY:\nchange\nBLOCKED: choice -- recommend: option')
    runner('build',message='BLOCKED: choice -- recommend: option — details')
    runner('build',{'LABEL_MISSING':'1','LABEL_FAIL':'1'})
    runner('build',{'LABEL_MISSING':'1'})
    runner('build',{'PR_FAIL':'1'},retry=True)
    runner('review',message='[BLOCKER] file:1 — fix\n[MAJOR] file:2 — fix\nVERDICT: changes-needed',overrides={'settings':{'review.post_as':'review'}})
    runner('resolve',{'PUSH_RETRY':'1'},message='RESOLUTION:\nFixed findings')
    runner('gate',{'GATE_EXIT':'1'},overrides={'flags':{'prs':'1,2,3'}})
    runner('gate',{'MERGE_FAIL':'1'},overrides={'flags':{'prs':'1,2'}})
    runner('gate',overrides={'settings':{'gate.command':'printf "configured gate\\n"'}})
    runner('gate',{'PINNED':'1'})
    runner('gate',{'PINNED':'1'},fixtures={'trust':{'data':{'repos':[{'trusted':True,'path':str(work)}]}}})
    runner('build',fixtures={'open':[pr]})
    runner('build',overrides={'branch':'main'})
    for role, step in [('review','post'),('resolve','comment')]:
        reset()
        directory = root / 'uncertain-unit'
        if directory.exists():
            shutil.rmtree(directory)
        directory.mkdir()
        prompt = directory/'prompt.md'
        prompt.write_text('Fixture prompt')
        spec = {'name':'lane','cwd':str(work),'base':'base','branch':'topic','ref':'17',
                'repo':{'remote':'fixture/repo'},'prompt_file':str(prompt),'settings':{}}
        (directory/'spec.json').write_text(json.dumps(spec))
        runenv = {**env,'AIRSHIP_UNIT_DIR':str(directory),'AIRSHIP_SPEC':str(directory/'spec.json'),'UNKNOWN_POST':'1'}
        argv = [binary,'--framework-builtin','default.'+role]
        first = invoke(argv,runenv)
        assert first.returncode == 1 and (root/'posted').read_text() == 'posted', first
        state = json.loads((directory/'runner.json').read_text())
        assert state['pending_delivery']['step'] == step and step not in state['steps'], state
        calls = (root/'calls').read_text()
        second = invoke(argv,runenv)
        assert second.returncode == 1
        later = (root/'calls').read_text()[len(calls):]
        assert 'gh\tpr\tcomment' not in later and 'gh\tpr\treview' not in later and 'airship\texec' not in later, later
        assert 'delivery is uncertain' in json.loads((directory/'result.json').read_text())['summary']

    recovery_cases = 0
    for effect in ['push-accepted-error', 'push-advanced', 'push-crash', 'push-advanced-resolve', 'pr-closed-error', 'pr-merged-crash', 'pr-absent', 'label-unknown', 'pr-open-error', 'pr-label-warning', 'pr-label-apply-warning', 'pr-ambiguous', 'pr-truncated', 'label-existing']:
        reset({'open':[]})
        directory = root / 'recovery-unit'
        if directory.exists():
            shutil.rmtree(directory)
        directory.mkdir()
        prompt = directory/'prompt.md'
        prompt.write_text('Fixture prompt')
        spec = {'name':'lane','cwd':str(work),'base':'base','branch':'topic','ref':'3',
                'repo':{'remote':'fixture/repo'},'prompt_file':str(prompt),'settings':{}}
        if effect.startswith('label-') or effect in ['pr-label-warning','pr-label-apply-warning']:
            spec['parent'] = 'owner'
        (directory/'spec.json').write_text(json.dumps(spec))
        runenv = {**env,'AIRSHIP_UNIT_DIR':str(directory),'AIRSHIP_SPEC':str(directory/'spec.json')}
        if effect.startswith('push-') and effect != 'push-crash':
            runenv['PUSH_ACCEPT_ERROR'] = '1'
        elif effect.startswith('pr-') and effect != 'pr-merged-crash':
            runenv['PR_ACCEPT_ERROR'] = '1'
        elif effect.startswith('label-'):
            runenv['LABEL_FAIL'] = '1'
            runenv['PR_FAIL'] = '1'
        if effect == 'pr-label-warning':
            runenv['LABEL_FAIL'] = '1'
        if effect == 'pr-label-apply-warning':
            runenv['LABEL_APPLY_FAIL'] = '1'
        argv = [binary,'--framework-builtin','default.resolve' if effect == 'push-advanced-resolve' else 'default.build']
        invoke(argv,runenv)
        state = json.loads((directory/'runner.json').read_text())
        if effect.startswith('push-'):
            assert state['push_intent'] == {'remote':'origin','ref':'refs/heads/topic','oid':'base','previous':''}, state
            state['steps'].pop('push', None)
            if effect.startswith('push-advanced'):
                (root/'remote-oid').write_text('advanced')
        elif effect.startswith('pr-'):
            state['steps'].pop('pr', None)
            intent = state['pr_intent']
            assert intent['head'] == 'topic' and intent['marker'] in (root/'accepted-body').read_text()
            if effect != 'pr-absent':
                matches = [{**pr,'state':'MERGED' if 'merged' in effect else 'OPEN' if 'open' in effect else 'CLOSED','body':(root/'accepted-body').read_text()}]
                if effect == 'pr-ambiguous':
                    matches.append({**matches[0], 'number':18})
                if effect == 'pr-truncated':
                    matches = [{**pr,'number':n,'body':'unrelated'} for n in range(300)]
                (root/'accepted-pr').write_text(json.dumps(matches))
        else:
            state['steps'].pop('owner-label', None)
            state['steps'].pop('pr', None)
            state.pop('pr_intent', None)
            state['pending_delivery'] = {'step':'owner-label'}
            runenv['LABEL_FAIL'] = '0'
            runenv['PR_FAIL'] = '0'
            runenv['LABEL_EXISTS'] = '1' if effect == 'label-existing' else '0'
        if effect == 'pr-absent':
            runenv['PR_ACCEPT_ERROR'] = '0'
        (directory/'runner.json').write_text(json.dumps(state))
        before = (root/'calls').read_text()
        second = invoke(argv,runenv)
        later = (root/'calls').read_text()[len(before):]
        assert 'git\tpush' not in later and 'git\tpull' not in later, later
        retry_create = effect == 'pr-absent' or effect.startswith('label-')
        assert later.count('gh\tpr\tcreate') == int(retry_create), later
        assert later.count('gh\tlabel\tcreate') == int(effect.startswith('label-')), later
        if effect.startswith('pr-'):
            listings = [line for line in later.splitlines() if line.startswith('gh\tpr\tlist')]
            assert len(listings) == 1 and '\t--state\tall\t' in listings[0] and '\t--head\ttopic' in listings[0] and '--search' not in listings[0], listings
        after = json.loads((directory/'runner.json').read_text())
        if effect in ['pr-closed-error','pr-merged-crash','pr-open-error','pr-absent','pr-label-warning','pr-label-apply-warning'] or effect.startswith('label-'):
            assert after['steps']['pr']['number'] == 17 and second.returncode == 0, (after,second)
        elif effect.startswith('push-') and not effect.startswith('push-advanced'):
            assert 'push' in after['steps'], after
        else:
            assert second.returncode == 1 and 'uncertain' in json.loads((directory/'result.json').read_text())['summary'], second
        if effect in ['pr-label-warning','pr-label-apply-warning']:
            warning = 'PR opened without owner label airship:owner: label creation failed.'
            assert after['steps']['pr']['warnings'] == [warning], after
            assert json.loads((directory/'result.json').read_text())['data']['warnings'] == [warning]
            assert 'gh\tlabel\tcreate' not in later, later
            assert (root/'calls').read_text().count('gh\tpr\tcreate') == (2 if effect == 'pr-label-apply-warning' else 1)
            assert '\n\n## Label warning\n' + warning in (root/'accepted-body').read_text()
        if effect == 'pr-absent':
            assert after['pr_intent']['marker'] != intent['marker'], after
            assert json.loads((root/'observed-intent').read_text())['pr_intent'] == after['pr_intent'], after
        if effect.startswith('label-'):
            assert 'pending_delivery' not in after and 'owner-label' in after['steps'], after
        recovery_cases += 1

    unknown = invoke([binary,'--framework-builtin','default.unknown'],env,{})
    assert unknown.returncode == 1 and json.loads(unknown.stdout)['error']['code'] == 'framework_hook_failed'
    print(json.dumps({'cases':count,'python_free_native_path':str(bins),'containment':'inherited','uncertain_delivery_cases':2,'recovery_cases':recovery_cases,'intended_differences':{}}))
