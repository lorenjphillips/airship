"""Codex rollout response items and lifecycle records → transcript events."""
from __future__ import annotations

import json
import re

from ..transcript import Parser, text


def _patch(value):
    """Convert the native apply_patch grammar to unified diff file headers and hunks."""
    files, old, new, hunks, chunk = [], None, None, [], []
    old_line, new_line = 1, 1
    def flush_chunk():
        nonlocal old_line, new_line
        if not chunk:
            return
        old_count = sum(not x.startswith('+') for x in chunk)
        new_count = sum(not x.startswith('-') for x in chunk)
        hunks.append(f'@@ -{old_line if old_count else 0},{old_count} +{new_line if new_count else 0},{new_count} @@')
        hunks.extend(chunk)
        old_line += old_count
        new_line += new_count
        chunk.clear()
    def flush_file():
        flush_chunk()
        if old is not None:
            files.extend(['--- ' + old, '+++ ' + new, *hunks])
        hunks.clear()
    for line in value.splitlines():
        operation = next((op for op in ('Update', 'Add', 'Delete') if line.startswith('*** ' + op + ' File: ')), None)
        if operation:
            flush_file()
            path = line.split(': ', 1)[1]
            old = '/dev/null' if operation == 'Add' else 'a/' + path
            new = '/dev/null' if operation == 'Delete' else 'b/' + path
            old_line, new_line = 1, 1
        elif line.startswith('*** Move to: '):
            new = 'b/' + line.removeprefix('*** Move to: ')
        elif line.startswith('@@'):
            flush_chunk()
        elif old is not None and line.startswith((' ', '+', '-')):
            chunk.append(line)
    flush_file()
    return '\n'.join(files) + '\n' if files else None


def _input(value):
    if isinstance(value, dict):
        return value
    try:
        parsed = json.loads(value)
        return parsed if isinstance(parsed, dict) else {'value': parsed}
    except (ValueError, TypeError):
        return {'input': value} if isinstance(value, str) else {}


def _tool(name, args):
    short = name.rsplit('.', 1)[-1]
    if short in ('exec_command', 'shell', 'shell_command', 'write_stdin'):
        command = args.get('cmd', args.get('command', args.get('chars', name)))
        return 'shell', ' '.join(command) if isinstance(command, list) else str(command)
    if short == 'apply_patch':
        return 'edit', 'Apply patch'
    if short in ('read_file', 'list_directory'):
        return 'read', str(args.get('path', name))
    if short in ('rg', 'grep', 'find_files'):
        return 'search', str(args.get('pattern', name))
    if name in ('web', 'web.run'):
        return 'web', str(args.get('query', name))
    if short in ('spawn_agent', 'wait_agent', 'send_message'):
        return 'task', str(args.get('message', name))
    if short == 'update_plan':
        return 'plan', name
    return 'other', name


class CodexParser(Parser):
    def feed(self, record: dict, offset: int) -> list[dict]:
        outer = record.get('type')
        p = record.get('payload')
        if not isinstance(p, dict):
            return []
        typ = p.get('type')
        key = p.get('id') or str(offset)
        if outer == 'turn_context':
            self.model = p.get('model')
            return []
        if outer == 'session_meta':
            return [self.event(record, 'session_start', 'notice', 'Session started.')]
        if outer == 'compacted':
            return [self.event(record, key, 'notice', p.get('message') or 'Conversation compacted.')]
        if outer == 'event_msg':
            # Message/reasoning event_msg records mirror response_item records. Only the latter
            # are canonical, so each message appears once even when the mirrors arrive first.
            if typ in ('context_compacted', 'turn_aborted', 'error', 'warning'):
                labels = {'context_compacted': 'Conversation compacted.', 'turn_aborted': 'Turn interrupted.',
                          'error': 'Request failed.', 'warning': 'Runtime warning.'}
                value = text(p.get('message')).strip() or text(p.get('reason')).strip()
                return [self.event(record, key, 'notice', value if value and value != typ else labels[typ])]
            return []
        if outer != 'response_item':
            return []
        if typ == 'message' and p.get('role') in ('user', 'assistant'):
            event = self.event(record, key, p['role'], p.get('content', []))
            if p['role'] == 'assistant' and isinstance(self.model, str):
                event['model'] = self.model
            return [event]
        if typ == 'reasoning':
            value = text(p.get('summary', [])) or text(p.get('content', []))
            return [self.event(record, key, 'thinking', value)] if value else []
        if typ in ('function_call', 'custom_tool_call', 'local_shell_call'):
            call_id = p.get('call_id') or p.get('id') or str(offset)
            name = p.get('name', 'shell' if typ == 'local_shell_call' else 'tool')
            raw = p.get('arguments', p.get('input', p.get('action', {})))
            args = _input(raw)
            category, title = _tool(name, args)
            patch = args.get('patch', args.get('input', raw))
            diff = _patch(str(patch)) if category == 'edit' else None
            return [self.call(record, call_id, name, args, category, title, diff)]
        if typ in ('function_call_output', 'custom_tool_call_output', 'local_shell_call_output'):
            raw = p.get('output', '')
            output = _input(raw)
            meta = output.get('metadata', {})
            meta = meta if isinstance(meta, dict) else {}
            exit_code = output.get('exit_code', meta.get('exit_code'))
            if exit_code is None and isinstance(raw, str):
                match = re.search(r'(?:Process exited with code|Exit code:)\s*(-?\d+)', raw)
                exit_code = int(match[1]) if match else None
            value = output.get('output', raw)
            if not isinstance(value, (str, list, dict)):
                value = str(value)
            failed = bool(output.get('error')) or output.get('success') is False or p.get('status') == 'failed'
            if isinstance(raw, str) and raw.lstrip().lower().startswith(('error:', 'failed to ')):
                failed = True
            return self.result(p.get('call_id') or p.get('id'), value, failed=failed, exit_code=exit_code)
        return []


def source(runtime, state, cache):
    """Resolve exact ownership, retrying misses even without directory changes."""
    from datetime import datetime, timezone
    from pathlib import Path
    from . import session
    from ..transcript import source_processes
    root = session._root() / 'sessions'
    from ... import util
    today = datetime.fromtimestamp(util.now(), timezone.utc)
    day = root / today.strftime('%Y/%m/%d')
    watched = {root, day.parent.parent, day.parent, day}
    old_path = cache.get('source_path')
    if old_path:
        parent = Path(old_path).parent
        while parent.is_relative_to(root):
            watched.add(parent)
            if parent == root:
                break
            parent = parent.parent
    def signature(path):
        try:
            st = path.stat()
            return str(path), st.st_ino, st.st_mtime_ns
        except OSError:
            return str(path), None, None
    directories = sorted(signature(path) for path in watched)
    cwd = str(Path(state.get('dir') or '').resolve())
    key = (state.get('session_id'), state.get('pane_pid'), state.get('launch_id'), cwd,
           state.get('transcript'), directories)
    now = util.now()
    age = now - cache.get('source_checked_at', 0)
    # A directory mtime changes at creation, before the writer necessarily opens
    # the file or finishes session_meta. Missing evidence must never be permanent.
    retry = age < 0 or age >= (5 if not cache.get('source_id') else 600)
    if key != cache.get('source_key') or retry:
        processes = source_processes(runtime, state, cache, refresh=True)
        rollouts = session.open_rollouts(cache.get('tree_pids', [])) if processes else []
        selected = session.select(rollouts, state.get('dir') or '')
        if processes and (not state.get('in_place') or rollouts):
            sid = session._meta(selected).get('id') if selected else None
            path = selected
        else:
            sid = state.get('session_id')
            path = state.get('transcript') if sid else None
            if not isinstance(path, str) or session._meta(path).get('id') != sid:
                path = runtime.transcript(sid, state.get('dir') or '') if sid else None
        cache.update(source_key=key, source_id=sid, source_path=path, source_checked_at=now)
    sid, path = cache.get('source_id'), cache.get('source_path')
    return sid, path if path and Path(path).is_file() else None
