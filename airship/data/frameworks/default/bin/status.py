"""Default framework JSON hook."""
import importlib.util
import datetime
from pathlib import Path
_spec = importlib.util.spec_from_file_location("_lib", Path(__file__).with_name("_lib.py"))
_lib = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_lib)
def _status(request):
    units, settings = request['input'].get('units', []), request['settings']
    cache = {}
    output = {}
    now = request['now']
    for unit in units:
        repo = unit.get('repo', {})
        cwd = unit.get('dir') or unit.get('cwd')
        key = repo.get('remote')
        if not key and cwd:
            try:
                common = _lib._run(['git','rev-parse','--git-common-dir'], cwd=cwd, check=False).stdout.strip()
                key = str((Path(cwd) / common).resolve()) if common else cwd
            except OSError:
                key = cwd
        chips = list((unit.get('result') or {}).get('chips', []))
        data = {}
        try:
            if key not in cache:
                spec = {'repo': repo, 'cwd': cwd}
                since = datetime.datetime.fromtimestamp(now-86400, datetime.timezone.utc).isoformat()
                cache[key] = (_lib._forge('pr-list', spec), _lib._forge('pr-merged-since', spec, since=since))
            opened, merged = cache[key]
            if unit.get('role') == 'orchestrator':
                owner = settings.get('labels.owner_prefix', 'airship:') + unit['name']
                own = lambda rows: [p for p in rows if owner in [x.get('name') if isinstance(x, dict) else x for x in p.get('labels', [])]]
                opened, merged = own(opened), own(merged)
                data = {'merged_24h': len(merged), 'merged_2h': sum(now-_lib._time(p.get('mergedAt')) < 7200 for p in merged), 'open': len(opened), 'oldest_open': min(opened, key=lambda p:p.get('createdAt', '')) if opened else None}
                chips.append({'text': str(data['merged_2h'])+' merged/2h', 'tone': 'ok'})
            else:
                branch = unit.get('branch') or unit.get('tags', {}).get('branch') or (unit.get('result') or {}).get('data', {}).get('branch')
                pr = next((p for p in opened if branch and p.get('headRefName') == branch), None)
                if pr:
                    chips.append({'text': 'PR #'+str(pr['number']), 'tone': 'info', 'url': pr.get('url', '')})
                    checks = pr.get('statusCheckRollup', []) or []
                    failed = any(c.get('conclusion') in ('FAILURE','CANCELLED','TIMED_OUT','ACTION_REQUIRED') for c in checks)
                    pending = any(c.get('status') != 'COMPLETED' for c in checks)
                    chips.append({'text': '✗' if failed else '…' if pending or not checks else '✓', 'tone': 'bad' if failed else 'muted' if pending else 'ok'})
                    if pr.get('reviewDecision') in ('APPROVED','CHANGES_REQUESTED'):
                        chips.append({'text': 'approved' if pr['reviewDecision']=='APPROVED' else 'changes', 'tone': 'ok' if pr['reviewDecision']=='APPROVED' else 'warn'})
        except Exception:
            pass
        output[unit['name']] = {'chips':chips, 'data':data}
    return {'units':output, 'host':{'chips':[], 'data':{}}}

if __name__ == "__main__":
    _lib._entry(["status.collect"], _status)
