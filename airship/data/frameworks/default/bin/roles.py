"""Default framework JSON hook."""
import importlib.util
import re
from pathlib import Path
_spec = importlib.util.spec_from_file_location("_lib", Path(__file__).with_name("_lib.py"))
_lib = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_lib)
def _resolve(request):
    data, settings = request['input'], request['settings']
    role, ref = data['role'], str(data.get('ref') or '')
    caller = data.get('caller', {})
    result = {'vars': {'title': ref}}
    spec = {'cwd': caller.get('cwd'), 'repo': caller.get('repo', {})}
    if role == 'build' and ref.isdigit():
        issue = _lib._forge('issue-get', spec, ref=ref)
        result['vars']['title'] = issue.get('title', ref)
        labels = [x['name'] if isinstance(x, dict) else x for x in issue.get('labels', [])]
        result['weight'] = 'light' if settings.get('labels.light', 'airship:light') in labels else 'heavy'
    elif role in ('review', 'resolve'):
        pr = _lib._forge('pr-get', spec, ref=ref)
        result['vars'].update(title=pr.get('title', ref), branch=pr['headRefName'], base=pr.get('baseRefName', 'main'))
        result['cwd'] = {'base': 'FETCH_HEAD', 'fetch': [_lib._forge('pr-fetch-refspec', spec, ref=ref)['refspec']]}
        if role == 'resolve':
            result['cwd'].update(branch=pr['headRefName'], detach=False)
            result['affinity'] = {'worktree_branch': pr['headRefName']}
            issue = re.search(r'(?i)closes\s+#(\d+)', pr.get('body', ''))
            if issue:
                linked = _lib._forge('issue-get', spec, ref=issue[1])
                labels = [x['name'] if isinstance(x, dict) else x for x in linked.get('labels', [])]
                result['weight'] = 'light' if settings.get('labels.light', 'airship:light') in labels else 'heavy'
    elif role == 'gate':
        prs = data.get('flags', {}).get('prs') or []
        if isinstance(prs, str):
            prs = prs.split(',')
        if any(not str(x).isdigit() for x in prs):
            return {'refuse': {'code': 'bad_prs', 'message': '--prs needs comma-separated PR numbers'}}
        result['needs'] = {'host_tags': settings.get('gate.host_tags', [])}
    if caller.get('unit') and caller.get('role') == 'orchestrator':
        result.update(parent=caller['unit'], tags={'owner': caller['unit']})
    return result

def _dry(request):
    # Also reached by `framework validate --deep`, whose probe input names no role.
    data = request.get('input') or {}
    role, ref = data.get('role'), str(data.get('ref') or '')
    result = {'vars': {'title': ref or '<title>'}}
    if role in ('review', 'resolve'):
        result['vars'].update(branch='<pr-branch>', base='main')
    caller = data.get('caller', {})
    if caller.get('unit') and caller.get('role') == 'orchestrator':
        result.update(parent=caller['unit'], tags={'owner': caller['unit']})
    return result

if __name__ == "__main__":
    _lib._entry(["role.resolve"], _resolve, _dry)
