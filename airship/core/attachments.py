"""Bounded file-backed context, staged on the unit host before normal send routing."""
from __future__ import annotations

import json
import hashlib
import codecs
import io
import os
import stat
import tarfile
from pathlib import Path

from .. import errors, inventory, runtimes, transport
from . import uploads

MAX_FILE = 20 * 1024 * 1024
MAX_TOTAL = 50 * 1024 * 1024
MAX_COUNT = 10
_IMAGES = {'.png', '.jpg', '.jpeg', '.gif', '.webp'}
# Formats whose native file readers can consume as context. Unknown binary formats fail explicitly.
_TEXT = {'.txt', '.md', '.rst', '.log', '.csv', '.tsv', '.json', '.jsonl', '.yaml', '.yml',
         '.toml', '.xml', '.html', '.css', '.js', '.jsx', '.ts', '.tsx', '.py', '.swift',
         '.rs', '.go', '.c', '.h', '.cpp', '.java', '.rb', '.sh', '.zsh', '.sql', '.diff',
         '.patch', '.svg', '.ini', '.cfg'}


def _identity(st):
    return st.st_dev, st.st_ino, st.st_size, st.st_mtime_ns, st.st_ctime_ns


def _inspect(raw, lines=None, *, snapshot=None):
    path = Path(raw).expanduser().absolute()
    suffix = path.suffix.lower()
    decoder = codecs.getincrementaldecoder('utf-8')() if suffix in _TEXT or not suffix else None
    valid_text = True
    line_count = 0
    last = b''
    def consume(block, final=False):
        nonlocal valid_text, line_count, last
        if snapshot is not None:
            snapshot.write(block)
        line_count += block.count(b'\n')
        if block:
            last = block[-1:]
        if decoder:
            if b'\0' in block:
                valid_text = False
            try:
                decoder.decode(block, final=final)
            except UnicodeError:
                valid_text = False
    try:
        # Resolve supported selection symlinks once, then refuse a new final link.
        resolved = path.resolve(strict=True)
        before = resolved.stat(follow_symlinks=False)
        if not stat.S_ISREG(before.st_mode):
            raise errors.usage('Attachments must be regular files; directories are not uploaded',
                               'attachment_type_unsupported', hint='Choose individual files.', details={'path': str(path)})
        size = before.st_size
        if size > MAX_FILE:
            raise errors.refused(f'{path.name} exceeds the 20 MiB attachment limit', 'attachment_too_large',
                                 hint='Choose a smaller file or a text excerpt.', details={'path': str(path), 'bytes': size, 'limit': MAX_FILE})
        digest = hashlib.sha256()
        # NONBLOCK prevents a concurrent FIFO replacement from hanging the CLI.
        with os.fdopen(os.open(resolved, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), 'rb') as stream:
            opened = os.fstat(stream.fileno())
            if not stat.S_ISREG(opened.st_mode):
                raise errors.usage('Attachments must be regular files', 'attachment_type_unsupported', hint='Choose individual files.')
            if _identity(opened) != _identity(before):
                raise errors.usage('Attachment changed before reading it', 'attachment_changed', hint='Choose the file again after it stops changing.')
            sample = stream.read(8192)
            digest.update(sample)
            consume(sample)
            read_size = len(sample)
            while block := stream.read(1024 * 1024):
                read_size += len(block)
                if read_size > MAX_FILE:
                    raise errors.refused('Attachment grew beyond the 20 MiB limit', 'attachment_too_large', hint='Choose a stable, smaller file.')
                digest.update(block)
                consume(block)
            consume(b'', final=True)
            if read_size != size or _identity(os.fstat(stream.fileno())) != _identity(opened):
                raise errors.usage('Attachment changed while reading it', 'attachment_changed', hint='Choose the file again after it stops changing.')
    except (OSError, RuntimeError) as exc:  # resolve() reports symlink loops as RuntimeError on 3.12
        raise errors.usage(f'Cannot read attachment: {path.name}', 'attachment_source_missing',
                           hint='Choose the file again.', details={'path': str(path)}) from exc
    kind = 'image' if suffix in _IMAGES else 'file'
    if kind == 'image':
        valid = ((suffix == '.png' and sample.startswith(b'\x89PNG\r\n\x1a\n')) or
                 (suffix in ('.jpg', '.jpeg') and sample.startswith(b'\xff\xd8\xff')) or
                 (suffix == '.gif' and sample.startswith((b'GIF87a', b'GIF89a'))) or
                 (suffix == '.webp' and sample[:4] == b'RIFF' and sample[8:12] == b'WEBP'))
    elif suffix == '.pdf':
        valid = sample.startswith(b'%PDF-')
    else:
        valid = decoder is not None and valid_text
    if not valid:
        raise errors.usage(f'Unsupported attachment type: {path.name}', 'attachment_type_unsupported',
                           hint='Use text, PDF, PNG, JPEG, GIF or WebP.', details={'path': str(path)})
    out = {'name': path.name, 'host_path': str(path), 'size': size, 'kind': kind, 'delivery': 'host_reference', 'sha256': digest.hexdigest()}
    if lines:
        if kind == 'image' or suffix == '.pdf':
            raise errors.usage('Line ranges require a text file', 'attachment_range_invalid')
        if len(lines) != 2 or any(type(n) is not int for n in lines) or not 1 <= lines[0] <= lines[1]:
            raise errors.usage('Use a positive inclusive START:END line range', 'attachment_range_invalid')
        if lines[1] > line_count + bool(last and last != b'\n'):
            raise errors.usage('The attachment range extends past the last line', 'attachment_range_invalid', hint='Choose lines within the file.')
        out.update(line_start=lines[0], line_end=lines[1])
    return out


def _pack_snapshots(items, snapshots):
    """Archive only inspected bytes, never reopen a selected source path."""
    buf = io.BytesIO()
    names = set()
    with tarfile.open(fileobj=buf, mode='w', format=tarfile.PAX_FORMAT) as tar:
        for item, snapshot in zip(items, snapshots):
            name = item['name']
            n = 2
            while name in names:
                p = Path(item['name'])
                name = f'{p.stem} ({n}){p.suffix}'
                n += 1
            names.add(name)
            member = tarfile.TarInfo(name)
            member.size, member.mode = item['size'], 0o400
            snapshot.seek(0)
            tar.addfile(member, snapshot)
    return buf.getvalue()


def _batch(items):
    if not isinstance(items, list) or any(not isinstance(x, dict) or type(x.get('size')) is not int or x['size'] < 0 or x.get('kind') not in ('file', 'image') for x in items):
        raise errors.usage('Invalid attachment descriptors', 'invalid_value')
    if len(items) > MAX_COUNT or sum(x['size'] for x in items) > MAX_TOTAL or any(x['size'] > MAX_FILE for x in items):
        raise errors.refused('Attachments exceed 10 files, 20 MiB per file or 50 MiB in total', 'attachment_too_large',
                             hint='Send fewer or smaller files.', details={'limit': MAX_TOTAL, 'file_limit': MAX_FILE, 'count_limit': MAX_COUNT})
    for item in items:
        path = item.get('host_path')
        if not isinstance(path, str) or '\0' in path or not Path(path).is_absolute():
            raise errors.usage('Attachment paths must be absolute host paths', 'invalid_value')
        if 'line_start' in item or 'line_end' in item:
            start, end = item.get('line_start'), item.get('line_end')
            if item['kind'] == 'image' or type(start) is not int or type(end) is not int or not 1 <= start <= end:
                raise errors.usage('Use a positive inclusive text line range', 'attachment_range_invalid')


def _support(runtime, items):
    rt = runtimes.get(runtime) if runtime else None
    if rt is None or not rt.caps.file_references:
        raise errors.refused('This runtime cannot accept file references', 'attachments_unsupported',
                             hint='Choose a runtime with file-reference support.')
    if any(a['kind'] == 'image' for a in items) and not rt.caps.image_references:
        raise errors.refused('This runtime cannot read image attachments', 'attachment_images_unsupported',
                             hint='Remove the image or choose a runtime with image-reference support.')
    return rt


def _prepare(ctx, ns):
    """Read controller-local inputs before forwarding; never reinterpret them on a worker."""
    if ns.draft and ns.queue:
        raise errors.usage('--draft cannot be combined with --queue', 'bad_args')
    try:
        staged = [json.loads(raw) for raw in (ns.attachment or [])]
        _batch(staged)
    except (ValueError, TypeError):
        raise errors.usage('Invalid attachment descriptor JSON', 'invalid_value') from None
    inputs = [(p, None) for p in (ns.attach or [])]
    for value in ns.attach_range or []:
        try:
            raw, start, end = value.rsplit(':', 2)
            inputs.append((raw, [int(start), int(end)]))
        except (ValueError, TypeError):
            raise errors.usage('Use --attach-range PATH:START:END', 'attachment_range_invalid') from None
    if not inputs:
        return
    if ctx.forwarded:
        raise errors.usage('Local attachment inputs must be staged before forwarding', 'bad_args')
    if len(inputs) + len(staged) > MAX_COUNT:
        raise errors.refused('Use at most 10 attachments', 'attachment_too_large', hint='Send fewer files.')
    host = ns.host or ctx.host_id
    remote = not inventory.is_local(ctx.cfg, host)
    snapshots = []
    items = []
    for p, lines in inputs:
        snapshot = io.BytesIO() if remote and not ctx.dry_run else None
        items.append(_inspect(p, lines, snapshot=snapshot))
        snapshots.append(snapshot)
        _batch(items + staged)
    from . import policy
    policy.forbid_forgery(ns.text or '')
    if not remote:
        from . import delivery
        unit = delivery._unit(ns.target)
        runtime = unit.runtime
    else:
        env = transport.call(ctx.cfg, host, ['show', ns.target])
        if not env.ok:
            raise errors.AirshipError.from_json(env.error or {})
        runtime = ((env.data or {}).get('unit') or {}).get('runtime')
    _support(runtime, items + staged)
    try:
        if remote and not ctx.dry_run:
            result = uploads._upload_payload(ctx.cfg, host, _pack_snapshots(items, snapshots))
        else:
            result = uploads.upload(ctx.cfg, host, [x['host_path'] for x in items], dry_run=ctx.dry_run)
    except (errors.AirshipError, OSError) as exc:
        raise errors.refused('Attachment upload failed', 'attachment_upload_failed',
                             hint='Check the destination host and retry the send.',
                             details={'cause': getattr(exc, 'code', 'io_error'), 'host': host}) from exc
    uploaded = result['paths'] if not ctx.dry_run else [x['host_path'] for x in items]
    if len(uploaded) != len(items) or not all(isinstance(p, str) and p.startswith('/') for p in uploaded):
        raise errors.refused('Attachment upload returned incomplete paths', 'attachment_upload_failed',
                             hint='Retry the send after checking the host connection.')
    for item, path in zip(items, uploaded):
        item.update(host_path=path, host=host)
    ns.attachment = list(ns.attachment or []) + [json.dumps(x, separators=(',', ':')) for x in items]
    ns.attach, ns.attach_range = [], []


def _validated(runtime, items, *, snapshot=False):
    _batch(items)
    _support(runtime, items)
    result = []
    snapshots = []
    for item in items:
        if not isinstance(item, dict) or not isinstance(item.get('host_path'), str) or not Path(item['host_path']).is_absolute():
            raise errors.usage('Invalid host attachment descriptor', 'invalid_value')
        lines = [item.get('line_start'), item.get('line_end')] if 'line_start' in item or 'line_end' in item else None
        content = io.BytesIO() if snapshot else None
        actual = _inspect(item['host_path'], lines, snapshot=content)
        if actual['size'] != item.get('size') or actual['kind'] != item.get('kind') or (item.get('sha256') and actual['sha256'] != item['sha256']):
            raise errors.usage('Attachment changed; choose the file again', 'attachment_changed', hint='Remove and reattach the changed file.')
        actual['host'] = item.get('host')
        result.append(actual)
        snapshots.append(content)
    _batch(result)
    _support(runtime, result)
    if snapshot:
        # Native tools read later. Give them a private read-only copy of the exact
        # bytes just validated, retained under the existing upload lifecycle.
        uploaded = uploads.receive(io.BytesIO(_pack_snapshots(result, snapshots)))
        for item, path in zip(result, uploaded['paths']):
            Path(path).chmod(0o400)
            item['host_path'] = path
    return result


def _text(runtime, text, items):
    return _support(runtime, items).attachment_text(text, items) if items else text


def _enrich(event, st, sid):
    """Join only exact, session-scoped native user messages; never manufacture feed rows."""
    if event.get('kind') != 'user':
        return event
    for receipt in reversed(st.get('attachment_receipts') or []):
        same_session = receipt.get('session_id') == sid or (
            receipt.get('session_id') is None and receipt.get('pane_pid') == st.get('pane_pid')
            and receipt.get('started') == st.get('started'))
        if same_session and receipt['native_text'] == event.get('text') and (event.get('ts') or receipt['created']) >= receipt['created'] - 1:
            return {**event, 'text': receipt['text'], 'attachments': receipt['attachments']}
    return event
