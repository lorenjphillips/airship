"""Bounded host-local derived transcript index and cross-host keyset pagination."""
from __future__ import annotations

import base64
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
from pathlib import Path
import sqlite3
import time

from .. import errors, inventory, paths, runtimes, store, transport
from ..runtimes.transcript import bounded, scan_records

_BUDGET = 2.0
_BYTES = 8 * 1024 * 1024


def _encode(value):
    return base64.urlsafe_b64encode(json.dumps(value, separators=(',', ':')).encode()).decode().rstrip('=')


def _decode(value, identity):
    if not value:
        return {'v': 1, 'q': identity}
    try:
        if len(value) > 262144:
            raise ValueError
        data = json.loads(base64.b64decode(value + '=' * (-len(value) % 4), altchars=b'-_', validate=True))
        if not isinstance(data, dict) or data.get('v') != 1 or data.get('q') != identity:
            raise ValueError
        if 'scan_after' in data and (not isinstance(data['scan_after'], list) or len(data['scan_after']) != 3 or any(not isinstance(x,str) for x in data['scan_after'])):
            raise ValueError
        if 'snapshot' in data and (not isinstance(data['snapshot'], str) or len(data['snapshot']) != 32):
            raise ValueError
        if 'key' in data and (not isinstance(data['key'], list) or len(data['key']) != 4
                or not isinstance(data['key'][0], (int, float)) or any(not isinstance(x, str) for x in data['key'][1:])):
            raise ValueError
        if 'hosts' in data and (not isinstance(data['hosts'], dict) or len(data['hosts']) > 128
                or any(not isinstance(h, str) or not isinstance(t, str) for h, t in data['hosts'].items())):
            raise ValueError
        return data
    except (ValueError, TypeError, UnicodeError):
        raise errors.usage('invalid search cursor or different query scope', 'invalid_value') from None


def _references(target=None):
    # Only recorded ownership is evidence; matching a working directory would leak unrelated sessions.
    refs = {}
    files = list(paths.transcript_refs().glob('*.json')) + list(paths.history_dir().glob('h-*.json'))
    if len(files) > 10000:
        raise errors.not_ready('too many retained session references', 'timeout', hint='Narrow the unit scope or remove obsolete history.')
    files += list(paths.state_dir().glob('*.json'))
    for file in files:
        raw = file if isinstance(file, dict) else store.read_json(file, {})
        if not isinstance(raw, dict) or not raw.get('name') or target and raw['name'] != target:
            continue
        if raw.get('session_id') and raw.get('runtime') and not raw.get('in_place'):
            key = (raw['name'], raw['runtime'], raw['session_id'])
            refs[key] = {**raw, 'dir': raw.get('dir', raw.get('cwd', ''))}
    return refs


def _text(event):
    tool = event.get('tool') or {}
    result = tool.get('result') or {}
    return '\n'.join(str(x) for x in (event.get('text'), tool.get('title'),
        json.dumps(tool['input'], ensure_ascii=False) if tool.get('input') else None,
        result.get('text'), result.get('diff')) if x)


def _snippet(value, query, deadline=None):
    # Fold small overlapping chunks; never allocate a position map for a whole tool output.
    needle = query.casefold()
    first = last = None
    for offset in range(0, len(value), 4096):
        if deadline is not None and time.monotonic() >= deadline:
            raise errors.not_ready('snippet read exceeded its deadline', 'timeout', hint='Retry with a smaller --limit.')
        start = max(0, offset - len(needle))
        chunk = value[start:offset + 4096]
        pos = chunk.casefold().find(needle)
        if pos < 0:
            continue
        positions = [i for i, char in enumerate(chunk) for _ in char.casefold()]
        first, last = start + positions[pos], start + positions[pos + len(needle) - 1] + 1
        break
    if first is None:
        return '', []
    start = max(0, first - 80); end = min(len(value), max(last, start + 280))
    snippet = value[start:end]
    folded = snippet.casefold()
    positions = [i for i, char in enumerate(snippet) for _ in char.casefold()]
    ranges = []; offset = 0
    while len(ranges) < 32:
        hit = folded.find(needle, offset)
        if hit < 0:
            break
        ranges.append([positions[hit], positions[hit + len(needle) - 1] + 1])
        offset = hit + len(needle)
    return snippet, ranges


class _Calls(dict):
    def __init__(self, db, source):
        super().__init__(); self.db, self.source = db, source

    def get(self, key, default=None):
        if key in self:
            return super().get(key, default)
        row = self.db.execute('SELECT payload FROM events WHERE source=? AND call_id=? ORDER BY seq DESC LIMIT 1', (self.source, key)).fetchone()
        return json.loads(row[0]) if row else default


def _local(ctx, query, target, limit, token, identity):
    cursor = _decode(token, identity)
    warnings = []
    refs = _references(target)
    deadline = time.monotonic() + _BUDGET
    if target and not refs:
        raise errors.not_found(f'no retained conversations for {target}', 'unit_not_found')
    with store.sqlite_index(paths.search_index()) as db:
        db.executescript('''
          CREATE TABLE IF NOT EXISTS sources (id TEXT PRIMARY KEY, offset INTEGER, identity TEXT, model TEXT, path TEXT);
          CREATE TABLE IF NOT EXISTS events (seq INTEGER PRIMARY KEY, source TEXT, event TEXT, call_id TEXT,
            unit TEXT, session TEXT, runtime TEXT, ts REAL, text TEXT, folded TEXT, payload TEXT);
          CREATE TABLE IF NOT EXISTS snapshots (id TEXT PRIMARY KEY, sources TEXT, ceiling INTEGER);
          CREATE INDEX IF NOT EXISTS event_anchor ON events(source,event,seq);
          CREATE INDEX IF NOT EXISTS event_order ON events(ts DESC,unit DESC,session DESC,event DESC);
          CREATE INDEX IF NOT EXISTS event_call ON events(source,call_id,seq);
        ''')
        sources = []
        complete = True
        if not cursor.get('snapshot'):
            budget = _BYTES
            for (unit, rt, sid), ref in sorted(refs.items()):
                if cursor.get('scan_after') and [unit,rt,sid] <= cursor['scan_after']:
                    continue
                key = hashlib.sha256(f'{unit}\0{rt}\0{sid}'.encode()).hexdigest(); sources.append(key)
                if budget <= 0 or time.monotonic() >= deadline:
                    complete = False; break
                runtime = runtimes.get(rt)
                row = db.execute('SELECT offset,identity,model,path FROM sources WHERE id=?', (key,)).fetchone()
                path = row[3] if row and row[3] and Path(row[3]).is_file() else runtime.transcript(sid, ref.get('dir') or '')
                if not path:
                    warnings.append(f'{unit}: session {sid} is unavailable'); cursor['scan_after'] = [unit,rt,sid]; continue
                if path.endswith('.zst'):
                    warnings.append(f'{unit}: compressed session {sid} is not indexed; decompress it to search'); cursor['scan_after'] = [unit,rt,sid]; continue
                try:
                    stat = Path(path).stat()
                    def signature_at(end):
                        with open(path, 'rb') as stream:
                            head = stream.read(min(end,128))
                            stream.seek(max(0,end-128))
                            anchor = stream.read(min(end,128))
                        return f'{stat.st_dev}:{stat.st_ino}:' + hashlib.sha256(head+anchor).hexdigest()
                    unchanged = row and row[0] <= stat.st_size and row[1] == signature_at(row[0])
                    offset, model = (row[0], row[2]) if unchanged else (0, None)
                    if row and not unchanged:
                        # Tombstones hide removed records from new snapshots; old cursors retain theirs.
                        db.execute('''INSERT INTO events(source,event,call_id,unit,session,runtime,ts,text,folded,payload)
                          SELECT source,event,call_id,unit,session,runtime,ts,'','','{}' FROM events e
                          WHERE source=? AND NOT EXISTS(SELECT 1 FROM events n WHERE n.source=e.source AND n.event=e.event AND n.seq>e.seq)''', (key,))
                    # Index immutable versions: existing result cursors keep their snapshot after appends.
                    parser = runtime.transcript_parser(sid); parser.model = model; parser.calls = _Calls(db, key)
                    initial = offset
                    for begin, end, record in scan_records(path, offset, deadline=deadline, byte_limit=budget):
                        if record is not None:
                            try:
                                changed = parser.feed(record, begin)
                            except (ValueError, TypeError, AttributeError, KeyError, OverflowError):
                                changed = []
                            for event in changed:
                                payload = json.dumps(event, ensure_ascii=False)
                                prior = db.execute('SELECT payload FROM events WHERE source=? AND event=? ORDER BY seq DESC LIMIT 1', (key, event['id'])).fetchone()
                                if not prior or prior[0] != payload:
                                    text = _text(event)
                                    db.execute('INSERT INTO events(source,event,call_id,unit,session,runtime,ts,text,folded,payload) VALUES(?,?,?,?,?,?,?,?,?,?)',
                                        (key,event['id'],(event.get('tool') or {}).get('call_id'),unit,sid,rt,event['ts'],text,text.casefold(),payload))
                            parser.events.clear(); parser.calls.clear()
                        else:
                            warnings.append(f'{unit}: malformed or oversized record skipped')
                        offset = end
                    budget -= offset - initial
                    db.execute('INSERT OR REPLACE INTO sources VALUES(?,?,?,?,?)', (key,offset,signature_at(offset),parser.model if isinstance(parser.model, str) else None,path))
                    # An incomplete final JSONL line is live data, not an unfinished index pass.
                    if offset < stat.st_size:
                        with open(path, 'rb') as stream:
                            stream.seek(offset)
                            complete = not stream.read(4 * 1024 * 1024 + 1).endswith(b'\n') and complete
                        if budget <= 0 or time.monotonic() >= deadline:
                            complete = False
                    if offset >= stat.st_size or complete:
                        cursor['scan_after'] = [unit,rt,sid]
                    if not complete:
                        break
                except OSError:
                    warnings.append(f'{unit}: session {sid} could not be read'); cursor['scan_after'] = [unit,rt,sid]
            if not complete:
                return {'results': [], 'complete': False, 'before': _encode(cursor), 'cursor': _encode(cursor), 'warnings': list(dict.fromkeys(warnings))[:20]}
            sources = [hashlib.sha256(f'{unit}\0{rt}\0{sid}'.encode()).hexdigest() for unit,rt,sid in sorted(refs)]
            cursor.pop('scan_after', None)
            ceiling = db.execute('SELECT COALESCE(MAX(seq),0) FROM events').fetchone()[0]
            import uuid
            cursor['snapshot'] = uuid.uuid4().hex
            db.execute('INSERT INTO snapshots VALUES(?,?,?)', (cursor['snapshot'], json.dumps(sources), ceiling))
        snapshot = db.execute('SELECT sources,ceiling FROM snapshots WHERE id=?', (cursor['snapshot'],)).fetchone()
        if not snapshot:
            raise errors.usage('expired search cursor; start a new search', 'invalid_value')
        sources, ceiling = json.loads(snapshot[0]), snapshot[1]
        if not sources:
            return {'results': [], 'complete': True, 'before': None, 'cursor': _encode(cursor), 'warnings': warnings[:20]}
        db.commit()
        deadline = time.monotonic() + _BUDGET
        key = cursor.get('key')
        placeholders = ','.join('?' for _ in sources)
        sql = f'''SELECT ts,unit,session,event,runtime,seq FROM events e
          WHERE source IN ({placeholders}) AND seq<=? AND instr(folded,?)>0
          AND NOT EXISTS(SELECT 1 FROM events n WHERE n.source=e.source AND n.event=e.event AND n.seq>e.seq AND n.seq<=?)'''
        params = [*sources, ceiling, query.casefold(), ceiling]
        if key:
            sql += ' AND (ts,unit,session,event)<(?,?,?,?)'; params.extend(key)
        sql += ' ORDER BY ts DESC,unit DESC,session DESC,event DESC LIMIT ?'; params.append(limit + 1)
        db.set_progress_handler(lambda: int(time.monotonic() >= deadline), 1000)
        rows = db.execute(sql, params)
        hits = []; more = False
        for _ in range(limit + 1):
            if hits and time.monotonic() >= deadline:
                more = True; break
            row = rows.fetchone()
            if row is None:
                break
            if len(hits) == limit:
                more = True; break
            ts, unit, sid, eid, rt, seq = row
            value = db.execute('SELECT text FROM events WHERE seq=?', (seq,)).fetchone()[0]
            snippet, ranges = _snippet(value, query, deadline)
            hits.append({'host': ctx.host_id, 'unit': unit, 'session_id': sid, 'event_id': eid,
                         'runtime': rt, 'ts': ts, 'snippet': snippet, 'ranges': ranges})
        rows.close(); db.set_progress_handler(None, 0)
        boundary = [hits[-1][k] for k in ('ts','unit','session_id','event_id')] if hits else None
        before = _encode({**cursor, 'key': boundary}) if more else None
        return {'results': hits, 'complete': True, 'before': before, 'cursor': _encode(cursor), 'warnings': list(dict.fromkeys(warnings))[:20]}


def cmd_search(ctx, a):
    query, target = a.query, a.target
    if not query.strip() or len(query) > 256 or not 1 <= a.limit <= 100:
        raise errors.usage('query must contain 1–256 characters; --limit must be 1–100', 'invalid_value')
    host = getattr(a, 'host', None) or ctx.host_id
    if target and ':' in target:
        explicit, target = inventory.parse_target(target, ctx.cfg)
        if getattr(a, 'host', None) and host != explicit:
            raise errors.usage('target host and --host disagree', 'bad_args')
        host = explicit
    identity = hashlib.sha256(json.dumps([query.casefold(),target,host]).encode()).hexdigest()
    cursor = _decode(a.before, identity)
    if host == ctx.host_id or host != 'all' and inventory.is_local(ctx.cfg, host):
        try:
            return _local(ctx, query, target, a.limit, a.before, identity)
        except sqlite3.OperationalError as exc:
            raise errors.not_ready('search is busy or exceeded its deadline', 'timeout', hint='Retry, or narrow the query to a unit.') from exc
    hosts = [h.id for h in inventory.hosts(ctx.cfg)] if host == 'all' else [host]
    def read(h):
        args = ['search', '--limit', str(a.limit)]
        token = cursor.get('hosts', {}).get(h)
        if token: args += ['--before', token]
        args += ['--', query] + ([target] if target else [])
        try:
            if inventory.is_local(ctx.cfg, h):
                local_id = hashlib.sha256(json.dumps([query.casefold(),target,ctx.host_id]).encode()).hexdigest()
                return h, _local(ctx, query, target, a.limit, token, local_id), None
            env = transport.call(ctx.cfg, h, args, timeout=8)
            if not env.ok and host == 'all' and (env.error or {}).get('code') == 'unit_not_found':
                return h, None, None
            return h, env.data if env.ok else None, env.error if not env.ok else None
        except errors.AirshipError as exc:
            if host == 'all' and exc.code == 'unit_not_found':
                return h, None, None
            return h, None, exc.to_json()
        except sqlite3.OperationalError:
            return h, None, errors.not_ready('search exceeded its deadline', 'timeout', hint='Retry with a narrower scope.').to_json()
    with ThreadPoolExecutor(max_workers=8) as pool:
        responses = list(pool.map(read, hosts))
    failures = {h: err for h, data, err in responses if err}
    pages = {h: data for h, data, err in responses if data}
    complete = all(p.get('complete') for p in pages.values())
    hits = sorted((r for p in pages.values() for r in p['results']), key=lambda r:(r['ts'],r['host'],r['unit'],r['session_id'],r['event_id']), reverse=True)[:a.limit] if complete else []
    tokens = {}
    more = not complete
    for h, p in pages.items():
        used = [r for r in hits if r['host'] == h]
        own_id = hashlib.sha256(json.dumps([query.casefold(),target,h]).encode()).hexdigest()
        start = _decode(p['cursor'], own_id)
        if used:
            r = used[-1]; start['key'] = [r['ts'],r['unit'],r['session_id'],r['event_id']]
        tokens[h] = _encode(start)
        more = more or bool(p['before']) or len(used) < len(p['results'])
    result = {'results':hits,'complete':complete,'before':_encode({'v':1,'q':identity,'hosts':tokens}) if more else None,
              'cursor':_encode(cursor),'warnings':[w for p in pages.values() for w in p.get('warnings',[])][:20]}
    if failures and host != 'all':
        failure = next(iter(failures.values()))
        raise errors.AirshipError(failure.get('kind', 'unreachable'), failure.get('message', 'search host failed'),
            code=failure.get('code'), hint=failure.get('hint'), details=failure.get('details'), data=result)
    if failures:
        raise errors.AirshipError('partial', 'some search hosts failed', data=result, details={'hosts':failures})
    return result


def _context(unit, sid, event_id, tail, full=False, before=None):
    """Read a search anchor from its bounded indexed snapshot, including closed units."""
    refs = _references(unit)
    pair = next(((rt, ref) for (name, rt, session), ref in refs.items() if session == sid), None)
    if pair is None:
        raise errors.usage('unknown retained session id', 'invalid_value')
    rt, ref = pair
    source = hashlib.sha256(f'{unit}\0{rt}\0{sid}'.encode()).hexdigest()
    with store.sqlite_index(paths.search_index()) as db:
        deadline = time.monotonic() + _BUDGET
        db.set_progress_handler(lambda: int(time.monotonic() >= deadline), 1000)
        try:
            prefix = """WITH latest AS (
              SELECT event,MAX(seq) seq,MIN(seq) position FROM events WHERE source=? GROUP BY event
            ), numbered AS (SELECT *,row_number() OVER(ORDER BY position) n FROM latest WHERE (SELECT payload FROM events WHERE seq=latest.seq) != '{}')
            SELECT e.payload,n.n FROM numbered n JOIN events e ON e.seq=n.seq """
            if before:
                rows = db.execute(prefix + 'WHERE n.n < (SELECT n FROM numbered WHERE event=?) ORDER BY n.n DESC LIMIT ?',
                                  (source,before,tail))
            elif not event_id:
                rows = db.execute(prefix + 'ORDER BY n.n DESC LIMIT ?', (source,tail))
            else:
                rows = db.execute(prefix + """WHERE n.n BETWEEN (SELECT n FROM numbered WHERE event=?) - ?
                          AND (SELECT n FROM numbered WHERE event=?) + ? ORDER BY n.n""",
                          (source,event_id,0 if full else tail//2,event_id,0 if full else tail//2))
            prepared = []
            for payload, position in rows:
                if time.monotonic() >= deadline:
                    raise errors.not_ready('context read exceeded its deadline', 'timeout', hint='Retry with a smaller --tail.')
                prepared.append((bounded(json.loads(payload), full=full), position))
            rows.close()
            rows = prepared[::-1] if before or not event_id else prepared
        except sqlite3.OperationalError as exc:
            if 'no such table' in str(exc):
                rows = []
            else:
                raise errors.not_ready('context read exceeded its deadline', 'timeout', hint='Search again to refresh the anchor.') from exc
        finally:
            db.set_progress_handler(None, 0)
    if not rows:
        raise errors.usage('unknown transcript event id; search again to refresh the index', 'invalid_value')
    return rt, [row[0] for row in rows], rows[0][1] > 1
