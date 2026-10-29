"""Shared transcript mechanics; native record interpretation belongs to each adapter."""
from __future__ import annotations

import copy
import difflib
import hashlib
import json

from .. import util
from .base import _timestamp


def text(value):
    if isinstance(value, str):
        return value
    if isinstance(value, list):
        return '\n'.join(text(x) for x in value if isinstance(x, (str, dict)))
    if isinstance(value, dict):
        return text(value.get('text', value.get('content', '')))
    return ''


def edit_diff(path, old, new):
    return '\n'.join(difflib.unified_diff(str(old).splitlines(), str(new).splitlines(),
                                        fromfile='a/' + path, tofile='b/' + path, lineterm='')) + '\n'


def bounded(event, *, full=False):
    """Cap UTF-8 bytes, including nested tool inputs, without modifying parser state."""
    event = copy.deepcopy(event)
    event['truncated'] = False
    def cap(value, limit=16384):
        if isinstance(value, str):
            raw = value.encode('utf-8')
            if len(raw) > limit:
                event['truncated'] = True
                return raw[:limit].decode('utf-8', 'ignore')
        return value
    if not full:
        event['text'] = cap(event['text'])
    if 'tool' in event:
        tool = event['tool']
        tool['title'] = cap(tool['title'].splitlines()[0] if tool['title'] else '', 1024)
        # Bound the serialized input as a whole, even for a large array of short strings.
        raw = json.dumps(tool['input'], ensure_ascii=False)
        if len(raw.encode('utf-8')) > 16384:
            preview = cap(raw, 16000)
            while len(json.dumps({'preview': preview}, ensure_ascii=False).encode()) > 16384:
                preview = preview[:len(preview) * 3 // 4]
            tool['input'] = {'preview': preview}
        if not full:
            for key, limit in (('text', 16384), ('diff', 65536)):
                tool['result'][key] = cap(tool['result'].get(key), limit)
    return event


class Parser:
    """Ordered, replace-by-id normalized events and tool pairing state."""
    def __init__(self, session_id: str):
        self.session_id = session_id
        self.events = {}
        self.calls = {}
        self.model = None

    def event(self, record, key, kind, value=''):
        digest = hashlib.sha256((self.session_id + '\0' + str(key)).encode()).hexdigest()[:32]
        event = {'id': digest, 'ts': _timestamp(record.get('timestamp')) or 0.0,
                 'kind': kind, 'text': text(value), 'truncated': False}
        self.events[event['id']] = event
        return event

    def call(self, record, call_id, name, args, category, title, diff=None):
        event = self.event(record, 'tool:' + call_id, 'tool')
        event['tool'] = {'call_id': call_id, 'name': name, 'category': category,
                         'title': str(title), 'input': args, 'status': 'running',
                         'result': {'text': None, 'diff': diff, 'exit': None}}
        self.calls[call_id] = event
        return event

    def result(self, call_id, value, *, failed=False, exit_code=None, diff=None):
        event = self.calls.get(call_id)
        if event is None:
            return []
        tool = event['tool']
        exit_code = exit_code if type(exit_code) is int else None
        tool['status'] = 'error' if failed or (exit_code is not None and exit_code != 0) else 'ok'
        tool['result'].update(text=text(value), exit=exit_code)
        if diff is not None:
            tool['result']['diff'] = diff
        return [event]

    def feed(self, record: dict, offset: int) -> list[dict]:
        return []


class Reader:
    """Incremental JSONL reader. Incomplete final lines wait for the next append."""
    def __init__(self, path: str, parser: Parser):
        self.path, self.parser = path, parser
        self.offset = 0
        self.identity = None
        self.signature = None
        self.anchor = b''
        self.compressed = path.endswith('.zst')

    def read(self):
        from pathlib import Path
        path = Path(self.path)
        changed = []
        try:
            stat = path.stat()
            identity = (stat.st_dev, stat.st_ino)
            signature = (identity, stat.st_size, stat.st_mtime_ns)
            if signature == self.signature:
                return False, []
            reset = self.identity is not None and (identity != self.identity or stat.st_size < self.offset)
            if not reset and self.anchor and not self.compressed:
                with path.open('rb') as stream:
                    stream.seek(self.offset - len(self.anchor))
                    reset = stream.read(len(self.anchor)) != self.anchor
            if reset:
                self.offset = 0
                self.parser = type(self.parser)(self.parser.session_id)
                self.anchor = b''
            self.identity = identity
            self.signature = signature
            if self.compressed:
                if self.offset:
                    return reset, []
                # Python 3.12 has no zstd codec. Use the optional native decoder, never a runtime.
                try:
                    result = util.run(['zstd', '-q', '-d', '-c', '--', self.path], timeout=30, input=b'')
                    if not result.ok:
                        raise OSError('cannot decode compressed history')
                    lines = result.out.encode('utf-8').splitlines(keepends=True)
                except OSError:
                    self.offset = stat.st_size or 1
                    return reset, [self.parser.event({}, 'compressed', 'notice',
                        'Compressed history unavailable: install zstd to read this session.')]
            else:
                with path.open('rb') as stream:
                    stream.seek(self.offset)
                    lines = stream.readlines()
            for raw in lines:
                if not raw.endswith(b'\n') and not self.compressed:
                    break
                offset = self.offset
                self.offset += len(raw)
                try:
                    record = json.loads(raw)
                    if isinstance(record, dict):
                        changed.extend(copy.deepcopy(self.parser.feed(record, offset)))
                except (ValueError, TypeError, AttributeError, KeyError, OverflowError):
                    continue  # Malformed and future native records are never fatal.
            if self.compressed:
                self.offset = stat.st_size or 1
            elif self.offset:
                with path.open('rb') as stream:
                    stream.seek(max(0, self.offset - 128))
                    self.anchor = stream.read(min(128, self.offset))
            return reset, changed
        except OSError:
            return False, []


def source_processes(runtime, state, cache, *, refresh=False):
    """Cache process ownership; idle follow never repeats a process-table scan."""
    from ..host import procs
    key = (state.get('pane_pid'), state.get('launch_id'))
    if key != cache.get('process_key') or refresh:
        root = state.get('pane_pid')
        tree = procs.proc_tree(root, procs.proc_table()) if root else []
        cache['processes'] = [p for p in tree if runtime.detect(p.get('args') or '')]
        cache['tree_pids'] = [p['pid'] for p in tree]
        cache['process_key'] = key
    return cache.get('processes', [])


def scan_records(path, offset, *, deadline, byte_limit=8 * 1024 * 1024):
    """Bounded JSONL scan for the derived search index; yields offsets and native records.

    A complete oversized line is skipped, with a sentinel, rather than allocated in memory.
    Incomplete trailing lines are retried on the next read.
    """
    import time
    with open(path, 'rb') as stream:
        stream.seek(offset)
        start = offset
        while time.monotonic() < deadline and stream.tell() - start < byte_limit:
            begin = stream.tell()
            raw = stream.readline(4 * 1024 * 1024 + 1)
            if not raw:
                return
            if len(raw) > 4 * 1024 * 1024:
                # Keep a bounded allocation even for a corrupt giant record.
                while raw and not raw.endswith(b'\n'):
                    raw = stream.readline(65536)
                    if time.monotonic() >= deadline:
                        yield begin, stream.tell(), None
                        return
                yield begin, stream.tell(), None
                continue
            if not raw.endswith(b'\n'):
                return
            try:
                record = json.loads(raw)
            except (ValueError, UnicodeError):
                record = None
            yield begin, stream.tell(), record if isinstance(record, dict) else None


def _files(root, *, deadline, depth=6):
    """Bound native transcript discovery without following directory symlinks."""
    import os
    import time
    from pathlib import Path
    pending = [(root, depth)]
    visited = 0
    while pending and visited < 50000 and time.monotonic() < deadline:
        directory, remaining = pending.pop()
        try:
            with os.scandir(directory) as entries:
                for entry in entries:
                    visited += 1
                    if visited >= 50000 or time.monotonic() >= deadline:
                        return
                    if entry.is_dir(follow_symlinks=False) and remaining:
                        pending.append((entry.path, remaining-1))
                    elif entry.is_file(follow_symlinks=False):
                        yield Path(entry.path)
        except OSError:
            continue
