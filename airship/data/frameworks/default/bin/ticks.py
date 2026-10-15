"""Default framework JSON hook."""
import importlib.util
import datetime
from pathlib import Path
_spec = importlib.util.spec_from_file_location("_lib", Path(__file__).with_name("_lib.py"))
_lib = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_lib)
def _ticks(request):
    data, settings, state = request['input'], request['settings'], dict(request.get('state', {}))
    now, id_ = request['now'], request['id']
    all_units = [u for h in data.get('all', {}).get('hosts', []) for u in h.get('units', [])]
    actions = []
    for unit in data.get('units', []):
        if unit.get('role') != 'orchestrator' or unit.get('move') or (unit.get('refresh') or {}).get('phase') or not unit.get('auto', True):
            continue
        name = unit['name']
        owned = [u for u in all_units if u.get('parent') == name]
        previous = state.get(name, {})
        update = dict(previous)
        text = ''
        if id_ == 'lane-done':
            seen = set(previous.get('seen', []))
            lines = []
            for lane in owned:
                result = lane.get('result')
                token = lane.get('id', lane['name']) + ':' + str(lane.get('started', ''))
                if result and token not in seen:
                    blocked = result.get('blocked', [])
                    line = lane['name'] + ' ' + result.get('status', 'done') + ': ' + result.get('summary', '')
                    if blocked:
                        line += '; ' + '; '.join(x['question']+' — recommend '+x['recommend'] for x in blocked)
                    lines.append(line)
                    seen.add(token)
            text = '\n'.join(lines)
            update['seen'] = sorted(seen)[-200:]
        else:
            gap = settings.get('tick.nudge_gap_minutes', 60)*60
            last_sent = max(previous.get('sent', 0), data.get('last_sent', {}).get(name, 0))
            if now-last_sent < gap:
                continue
            due = False
            if id_ == 'idle':
                running = any(u.get('activity') not in ('done','failed','stopped') for u in owned)
                minutes = settings.get('tick.idle_minutes_with_lanes', 20) if running else settings.get('tick.idle_minutes', 45)
                due = unit.get('activity') == 'idle' and now-unit.get('since', now) >= minutes*60
            else:
                spec = {'cwd': unit.get('dir') or unit.get('cwd'), 'repo': unit.get('repo', {})}
                label = settings.get('labels.owner_prefix','airship:')+name
                try:
                    since = datetime.datetime.fromtimestamp(now-86400, datetime.timezone.utc).isoformat()
                    merged = _lib._forge('pr-merged-since', spec, label=label, since=since)
                    if id_ == 'stall':
                        opened = _lib._forge('pr-list', spec, label=label)
                        last = max([_lib._time(p.get('mergedAt')) for p in merged] or [unit.get('started', now)])
                        due = bool(opened) and now-last >= settings.get('tick.stall_hours', 2)*3600
                    elif id_ == 'gate-due':
                        gates = [u for u in owned if u.get('tags',{}).get('role') == 'gate']
                        last_gate = max([u.get('started',0) for u in gates] or [unit.get('started',now)])
                        count = sum(_lib._time(p.get('mergedAt')) > last_gate for p in merged)
                        due = count >= settings.get('gate.every_merges',6) or count > 0 and now-last_gate >= settings.get('gate.every_hours',2)*3600
                except Exception:
                    continue
            if due:
                text = (Path(__file__).parent.parent/'prompts'/('tick-'+id_+'.md')).read_text().strip()
                update['sent'] = now
        if text and '[answer' not in text.lower():
            stamp = datetime.datetime.fromtimestamp(now, datetime.timezone.utc).strftime('%H:%M')
            actions.append({'unit':name, 'kind':'send', 'text':'[airship-tick '+stamp+' '+id_+'] '+text})
            state[name] = update
    return {'actions':actions}, state

if __name__ == "__main__":
    _lib._entry(["tick.check"], _ticks)
