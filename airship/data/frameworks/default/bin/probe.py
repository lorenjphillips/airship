"""Default framework JSON hook."""
import importlib.util
import re
from pathlib import Path
_spec = importlib.util.spec_from_file_location("_lib", Path(__file__).with_name("_lib.py"))
_lib = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_lib)
def _probe(request):
    busy = any(re.search(r'\bgh\s+pr\s+merge\b', p.get('argv', '') if isinstance(p.get('argv'), str) else ' '.join(p.get('argv', []))) for p in request['input'].get('process_tree', []))
    return {'busy': busy, 'reason': 'merge in progress' if busy else ''}

if __name__ == "__main__":
    _lib._entry(["refresh.busy"], _probe)
