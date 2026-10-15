"""Default framework JSON hook."""
import importlib.util
from pathlib import Path
_spec = importlib.util.spec_from_file_location("_lib", Path(__file__).with_name("_lib.py"))
_lib = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_lib)
def _move(request):
    data = request['input']
    if data.get('side') != 'src':
        return {'checks': []}
    unit = data.get('unit', {})
    spec = data.get('spec', {})
    try:
        prs = _lib._forge('pr-list', spec, head=spec.get('branch') or unit.get('tags', {}).get('branch'))
    except Exception:
        return {'checks': []}
    running = any(c.get('status') in ('IN_PROGRESS', 'QUEUED', 'PENDING') for p in prs for c in p.get('statusCheckRollup', []) or [])
    return {'checks': [{'id': 'framework.checks', 'level': 'info', 'title': 'checks continue on the forge; unaffected'}] if running else []}

if __name__ == "__main__":
    _lib._entry(["move.preflight"], _move)
