"""Claude Code session JSONL → transcript events (no sidechain conversations)."""
from __future__ import annotations

from ..transcript import Parser, edit_diff, text


def _tool(name, args):
    categories = {'Bash': 'shell', 'Edit': 'edit', 'MultiEdit': 'edit', 'Write': 'edit',
                  'Read': 'read', 'Glob': 'search', 'Grep': 'search', 'WebSearch': 'web',
                  'WebFetch': 'web', 'Task': 'task', 'Agent': 'task', 'TodoWrite': 'plan',
                  'EnterPlanMode': 'plan', 'ExitPlanMode': 'plan'}
    title = next((args[k] for k in ('command', 'file_path', 'pattern', 'query', 'url', 'description')
                  if isinstance(args.get(k), str)), name)
    diff = None
    if name in ('Edit', 'Write', 'MultiEdit'):
        path = str(args.get('file_path', 'file'))
        edits = args.get('edits', []) if name == 'MultiEdit' else [args]
        diff = ''.join(edit_diff(path, e.get('old_string', ''), e.get('new_string', e.get('content', '')))
                       for e in edits if isinstance(e, dict))
    return categories.get(name, 'other'), title, diff


class ClaudeParser(Parser):
    def feed(self, record: dict, offset: int) -> list[dict]:
        if record.get('isSidechain'):
            return []
        kind = record.get('type')
        key = record.get('uuid') or str(offset)
        if kind in ('summary', 'system', 'error'):
            subtype = record.get('subtype')
            if kind == 'system' and subtype not in ('compact_boundary', 'local_command', 'stop_hook_summary', 'session_start', 'api_error'):
                return []
            value = next((text(record.get(field)).strip() for field in ('summary', 'content', 'message', 'stopReason', 'reason')
                          if text(record.get(field)).strip()), '')
            if value == subtype:
                value = ''
            if subtype == 'stop_hook_summary' and not value:
                # Hook counters and successful completion metadata are not conversation text.
                return []
            labels = {'compact_boundary': 'Conversation compacted.', 'local_command': 'Local command completed.',
                      'session_start': 'Session started.', 'api_error': 'Request failed.'}
            value = value or labels.get(subtype, 'Conversation summarized.' if kind == 'summary' else 'Request failed.')
            return [self.event(record, key, 'notice', value)]
        if kind not in ('user', 'assistant'):
            return []
        msg = record.get('message')
        if not isinstance(msg, dict):
            return []
        content = msg.get('content', [])
        if isinstance(content, str):
            content = [{'type': 'text', 'text': content}]
        if not isinstance(content, list):
            return []
        out = []
        for i, block in enumerate(content):
            if not isinstance(block, dict):
                continue
            typ = block.get('type')
            if typ in ('text', 'thinking', 'redacted_thinking'):
                value = block.get('thinking', '') if typ == 'thinking' else block.get('text', '')
                if typ == 'redacted_thinking':
                    value = 'Thinking is unavailable.'
                event = self.event(record, f'{key}:{i}', 'thinking' if typ != 'text' else kind, value)
                if kind == 'assistant' and typ == 'text' and isinstance(msg.get('model'), str):
                    event['model'] = msg['model']
                if record.get('isCompactSummary') or record.get('isApiErrorMessage') or event['text'].startswith('[Request interrupted'):
                    event['kind'] = 'notice'
                    event.pop('model', None)
                out.append(event)
            elif typ == 'tool_use' and isinstance(block.get('id'), str):
                args = block.get('input') if isinstance(block.get('input'), dict) else {}
                name = str(block.get('name', 'tool'))
                category, title, diff = _tool(name, args)
                out.append(self.call(record, block['id'], name, args, category, title, diff))
            elif typ == 'tool_result':
                result = record.get('toolUseResult')
                result = result if isinstance(result, dict) else {}
                exit_code = result.get('exitCode', result.get('exit_code'))
                out.extend(self.result(block.get('tool_use_id'), block.get('content', ''),
                                       failed=bool(block.get('is_error')), exit_code=exit_code))
        return out


def source(runtime, state, cache):
    from pathlib import Path
    from . import session
    from ..transcript import source_processes
    sid = state.get('session_id')
    for process in source_processes(runtime, state, cache):
        record = session.pid_session(process['pid'])
        if record:
            sid = record['sessionId']
            break
    path = state.get('transcript') if sid and sid == state.get('session_id') else None
    if not isinstance(path, str) or Path(path).name != sid + '.jsonl' or not Path(path).is_file():
        path = runtime.transcript(sid, state.get('dir') or '') if sid else None
    return sid, path
