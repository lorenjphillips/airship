"""Read-only transcript paging and incremental following, independent of runtime policy."""
from __future__ import annotations

import argparse
import base64
import json

from .. import errors, runtimes
from ..context import Ctx
from ..host.filewatch import FileWatch
from ..runtimes.transcript import Reader, bounded
from . import attachments, state, units


def _cursor(session_id, event_id):
    return base64.urlsafe_b64encode(json.dumps([session_id, event_id], separators=(',', ':')).encode()).decode().rstrip('=')


def _before(value, session_id, events):
    try:
        sid, event_id = json.loads(base64.b64decode(value + '=' * (-len(value) % 4), altchars=b'-_', validate=True))
        if sid != session_id:
            raise ValueError
        return next(i for i, e in enumerate(events) if e['id'] == event_id)
    except (ValueError, TypeError, StopIteration):
        raise errors.usage('invalid or expired transcript cursor', 'invalid_value') from None


def _source(runtime, st, cache):
    if st.get('in_place'):
        return None, None
    return runtime.transcript_source(st, cache)


def cmd_transcript(ctx: Ctx, a: argparse.Namespace) -> dict:
    if a.tail < 1:
        raise errors.usage('--tail must be positive', 'invalid_value')
    if a.full and (a.follow or a.before):
        raise errors.usage('--full cannot be combined with --follow or --before', 'bad_args')
    st = state.get(a.target)
    u = units._from_state(st) if st else units.find(a.target)
    st = st or u.to_json()
    runtime = runtimes.get(u.runtime) if u.runtime else None
    source_cache = {}
    sid, path = _source(runtime, st, source_cache) if runtime else (None, None)
    data = {'unit': u.name, 'host': ctx.host_id, 'runtime': u.runtime, 'session_id': sid,
            'events': [], 'before': None, 'cursor': None}
    reader = Reader(path, runtime.transcript_parser(sid)) if path else None
    if reader:
        reader.read()
    events = list(reader.parser.events.values()) if reader else []
    end = _before(a.before, sid, events) if a.before else len(events)
    start = max(0, end - a.tail)
    if a.full:
        selected = [e for e in events if e['id'] == a.full]
        if not selected:
            raise errors.usage('unknown transcript event id', 'invalid_value')
    else:
        selected = events[start:end]
    data['events'] = [bounded(attachments._enrich(e, st, sid), full=bool(a.full)) for e in selected]
    data['before'] = _cursor(sid, selected[0]['id']) if start and selected and not a.full else None
    data['cursor'] = _cursor(sid, events[-1]['id']) if events else None
    if not a.follow:
        return data

    def emit(event, kind='transcript'):
        ctx.emit({'type': kind, 'unit': u.name, 'host': ctx.host_id, 'data': event})
    for event in data['events']:
        emit(event)
    with FileWatch(path, ctx.stdin) as watch:
        while watch.wait():
            current = state.get(u.name)
            if current is None:
                return data
            # State is authoritative and cheap: no process-table or pane polling in the loop.
            if current.get('runtime') != u.runtime:
                emit({'session_id': None}, 'transcript_reset')
                return data
            current_sid, current_path = _source(runtime, current, source_cache) if runtime else (None, None)
            # A rotation may briefly leave the pathname absent. Keep waiting for replacement.
            if current_sid is None and current.get('session_id') == st.get('session_id') and path:
                current_sid, current_path = sid, path
            if current_sid != sid or current_path != path:
                emit({'session_id': current_sid}, 'transcript_reset')
                return data
            if reader:
                reset, changed = reader.read()
                if reset:
                    watch.rearm()
                    emit({'session_id': sid}, 'transcript_reset')
                for event in changed:
                    emit(bounded(attachments._enrich(event, current, sid)))
    return data
