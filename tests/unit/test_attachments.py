"""Synthetic files, fake panes and in-process transport; no native runtime or host IO."""
import argparse
import io
import json
import os
import stat
import tarfile
from dataclasses import replace
from pathlib import Path
from unittest import mock

from airship import config, errors, transport, util
from airship.cli import catalog, main
from airship.core import attachments, delivery, queue, state, uploads
from airship.model import Envelope
from airship.runtimes.claude.adapter import Claude
from airship.runtimes.codex.adapter import Codex
from airship.runtimes.stub.adapter import Stub
from tests.unit.test_inbox import InboxCase


class AttachmentTests(InboxCase):
    def setUp(self):
        super().setUp()
        self.rt.caps = replace(self.rt.caps, file_references=True, image_references=True)
        self.file = Path(self.temp.name) / 'notes with spaces.md'
        self.file.write_text('one\ntwo\nthree\n')
        self.image = Path(self.temp.name) / 'layout.png'
        self.image.write_bytes(b'\x89PNG\r\n\x1a\n' + b'synthetic-image')

    def descriptor(self, path=None):
        return attachments._inspect(str(path or self.file))

    def cli(self, *args):
        return main.dispatch(['send', self.u.name, '--text', 'Read these', *args],
                             {'cfg': self.cfg, 'host_id': 'local', 'caller': self.ctx.caller, 'fw': self.fw})

    def test_send_stages_files_and_returns_descriptors_and_native_text(self):
        result = self.cli('--attach', str(self.file), '--attach', str(self.image))
        self.assertTrue(result.ok, result.error)
        self.assertEqual([x['kind'] for x in result.data['attachments']], ['file', 'image'])
        self.assertEqual(result.data['attachments'][0]['host_path'], str(self.file))
        receipt = state.get(self.u.name)['attachment_receipts'][-1]
        self.assertEqual(self.server.sent[0][1], self.rt.attachment_text('Read these', receipt['attachments']))
        for source, item in zip((self.file, self.image), receipt['attachments']):
            snapshot = Path(item['host_path'])
            self.assertEqual(snapshot.read_bytes(), source.read_bytes())
            self.assertEqual(stat.S_IMODE(snapshot.stat().st_mode), 0o400)
            self.assertEqual(stat.S_IMODE(snapshot.parent.stat().st_mode), 0o700)
        self.assertEqual(util.schema_errors(catalog.load_schema('send'), result.data), [])

    def test_queue_keeps_descriptors_on_edit_and_delivery_and_enriches_native_event(self):
        item = self.descriptor()
        self.server.screens[self.u.pane_id] = 'esc to interrupt'
        sent = delivery.send(self.ctx, self.u.name, 'Read this', queue=True, attachments=[item])
        snapshot = queue.cmd_queue(self.ctx, argparse.Namespace(target=self.u.name, action='ls'))
        self.assertEqual(snapshot['messages'][0]['attachments'], sent['attachments'])
        queue.cmd_queue(self.ctx, argparse.Namespace(target=self.u.name, action='edit', message_id=sent['message_id'], revision=snapshot['revision'], text='Read precisely'))
        self.server.screens[self.u.pane_id] = '> '
        self.assertEqual(delivery.flush_outbox(self.u.name), 1)
        native = self.server.sent[-1][1]
        event = {'id': 'user-1', 'kind': 'user', 'text': native, 'ts': util.now()}
        joined = attachments._enrich(event, state.get(self.u.name), 'sid')
        self.assertEqual(joined['text'], 'Read precisely')
        self.assertEqual(joined['attachments'][0]['name'], self.file.name)
        self.assertNotIn('attachments', attachments._enrich(event, state.get(self.u.name), 'other-session'))
        snapshot = queue.cmd_queue(self.ctx, argparse.Namespace(target=self.u.name, action='ls'))
        self.assertEqual(snapshot['messages'][0]['status'], 'delivered')
        self.assertEqual(util.schema_errors(catalog.load_schema('queue'), snapshot), [])

    def test_same_size_changes_and_missing_queued_files_never_touch_pane(self):
        for missing in (False, True):
            with self.subTest(missing=missing):
                self.file.write_text('original')
                self.server.screens[self.u.pane_id] = 'esc to interrupt'
                delivery.send(self.ctx, self.u.name, 'context', queue=True, attachments=[self.descriptor()])
                if missing: self.file.unlink()
                else: self.file.write_text('modified')
                self.server.screens[self.u.pane_id] = '> '
                self.assertEqual(delivery.flush_outbox(self.u.name), 0)
                head = state.get(self.u.name)['outbox'][0]
                self.assertEqual(head['error']['code'], 'attachment_source_missing' if missing else 'attachment_changed')
                self.assertEqual(self.server.sent, [])
                state.update(self.u.name, outbox=[])

    def test_file_and_batch_limits_directories_binary_and_bad_images(self):
        self.assertError('attachment_type_unsupported', attachments._inspect, self.temp.name)
        late = Path(self.temp.name) / 'late.md'; late.write_bytes(b'x' * 8192 + b'\0binary')
        self.assertError('attachment_type_unsupported', attachments._inspect, str(late))
        late.write_bytes(b'x' * 8191 + '€'.encode() + b'\n')
        self.assertEqual(attachments._inspect(str(late))['kind'], 'file')
        binary = Path(self.temp.name) / 'archive.zip'; binary.write_bytes(b'PK\0binary')
        self.assertError('attachment_type_unsupported', attachments._inspect, str(binary))
        self.image.write_text('not an image')
        self.assertError('attachment_type_unsupported', attachments._inspect, str(self.image))
        with mock.patch.object(attachments, 'MAX_FILE', 2):
            self.assertError('attachment_too_large', attachments._inspect, str(self.file))
        with mock.patch.object(attachments, 'MAX_TOTAL', 2):
            self.assertError('attachment_too_large', attachments._batch, [self.descriptor()])
        self.assertError('attachment_too_large', attachments._batch, [self.descriptor()] * 11)

    def test_capability_refusals_happen_before_upload_or_input(self):
        for field, code, path in [('file_references', 'attachments_unsupported', self.file), ('image_references', 'attachment_images_unsupported', self.image)]:
            caps = self.rt.caps
            self.rt.caps = replace(caps, **{field: False})
            with mock.patch.object(uploads, 'upload', side_effect=AssertionError('must not upload')):
                result = self.cli('--attach', str(path))
            self.assertFalse(result.ok); self.assertEqual(result.error['code'], code)
            self.rt.caps = caps
        self.assertEqual(self.server.sent, [])

    def test_ranges_and_descriptor_validation_and_attachment_only_send(self):
        result = self.cli('--attach-range', str(self.file) + ':2:3')
        self.assertTrue(result.ok, result.error)
        self.assertEqual(result.data['attachments'][0]['line_start'], 2)
        for value in ('bad', str(self.file) + ':0:3', str(self.file) + ':3:2', str(self.file) + ':1:9', str(self.image) + ':1:2'):
            result = self.cli('--attach-range', value)
            self.assertEqual(result.error['code'], 'attachment_range_invalid')
        for raw in ('not-json', '[]', '{"kind":"image"}', 'null'):
            result = self.cli('--attachment', raw)
            self.assertEqual(result.error['code'], 'invalid_value')
        self.assertEqual(delivery.send(self.ctx, self.u.name, '', attachments=[self.descriptor()])['result'], 'sent')

    def test_dry_run_and_failed_upload_keep_input_untouched(self):
        result = self.cli('--attach', str(self.file), '--dry-run')
        self.assertTrue(result.ok, result.error); self.assertEqual(self.server.sent, [])
        self.assertFalse((Path(self.temp.name) / 'uploads').exists())
        with mock.patch.object(uploads, 'upload', side_effect=errors.unreachable('offline')):
            result = self.cli('--attach', str(self.file))
        self.assertEqual(result.error['code'], 'attachment_upload_failed')
        self.assertEqual(self.server.sent, [])

    def test_native_adapters_own_reference_and_image_instruction(self):
        items = [self.descriptor(self.image), attachments._inspect(str(self.file), [1, 2])]
        self.assertIn('Read', Claude().attachment_text('inspect', items))
        self.assertIn('view_image', Codex().attachment_text('inspect', items))
        for rt in (Claude(), Codex(), Stub()):
            text = rt.attachment_text('inspect', items)
            self.assertIn(json.dumps(str(self.image)), text)
            self.assertIn('lines 1–2', text)

    def test_remote_upload_happens_on_controller_before_forwarding_send(self):
        cfg = config.Config(raw={'self': 'local', 'hosts': {'local': {}, 'box-a': {'ssh': 'box-a'}}})
        calls = []
        def remote(cfg, host, argv, *, input=None, timeout=60):
            calls.append((host, argv))
            if argv[0] == 'show':
                return Envelope(command='send', host=host, ok=True, data={'unit': {'runtime': 'fake'}})
            if argv[0] == '_upload':
                self.assertIsInstance(input, bytes)
                return Envelope(command='send', host=host, ok=True, data={'paths': ['/remote/uploads/notes.md'], 'dir': '/remote/uploads'})
            self.assertEqual(argv[0], 'send')
            self.assertNotIn('--attach', argv)
            item = json.loads(argv[argv.index('--attachment') + 1])
            self.assertEqual(item['host_path'], '/remote/uploads/notes.md')
            self.assertEqual(item['size'], self.file.stat().st_size)
            return Envelope(command='send', host=host, ok=True, data={'result': 'queued', 'attachments': [item]})
        with mock.patch.object(transport, 'call', side_effect=remote):
            result = main.dispatch(['send', 'box-a:planner', '--text', 'Read', '--attach', str(self.file), '--queue'], {'cfg': cfg, 'host_id': 'local', 'caller': self.ctx.caller})
        self.assertTrue(result.ok, result.error)
        self.assertEqual([argv[0] for _, argv in calls], ['show', '_upload', 'send'])

    def test_swap_after_inspection_never_uploads_unselected_bytes(self):
        cfg = config.Config(raw={'self': 'local', 'hosts': {'local': {}, 'box-a': {'ssh': 'box-a'}}})
        selected = Path(self.temp.name) / 'selected.md'
        outside = Path(self.temp.name) / 'outside.md'
        outside.write_bytes(b'unselected private bytes')
        for replacement in ('file', 'symlink', 'directory'):
            with self.subTest(replacement=replacement):
                if selected.is_dir() and not selected.is_symlink():
                    (selected / 'outside.md').unlink()
                    selected.rmdir()
                elif selected.exists() or selected.is_symlink():
                    selected.unlink()
                selected.write_bytes(b'inspected bytes')
                packed = []
                def remote(cfg, host, argv, *, input=None, timeout=60):
                    if argv[0] == 'show':
                        # Runtime discovery is between inspection and packing. The flip
                        # is real filesystem IO; only the process boundary is mocked.
                        selected.unlink()
                        if replacement == 'symlink':
                            selected.symlink_to(outside)
                        elif replacement == 'directory':
                            selected.mkdir()
                            (selected / 'outside.md').write_bytes(outside.read_bytes())
                        else:
                            selected.write_bytes(outside.read_bytes())
                        return Envelope(command='show', host=host, ok=True, data={'unit': {'runtime': 'fake'}})
                    if argv[0] == '_upload':
                        with tarfile.open(fileobj=io.BytesIO(input)) as archive:
                            packed.extend(archive.extractfile(m).read() for m in archive if m.isfile())
                        return Envelope(command='_upload', host=host, ok=True, data=uploads.receive(io.BytesIO(input)))
                    item = json.loads(argv[argv.index('--attachment') + 1])
                    actual = attachments._validated('fake', [item])[0]
                    self.assertEqual(Path(actual['host_path']).read_bytes(), b'inspected bytes')
                    return Envelope(command='send', host=host, ok=True, data={'result': 'queued'})
                with mock.patch.object(transport, 'call', side_effect=remote):
                    result = main.dispatch(['send', 'box-a:planner', '--text', 'Read', '--attach', str(selected)],
                                           {'cfg': cfg, 'host_id': 'local', 'caller': self.ctx.caller})
                self.assertTrue(result.ok, result.error)
                self.assertNotIn(outside.read_bytes(), packed)
                if result.ok:
                    self.assertEqual(packed, [b'inspected bytes'])

    def test_native_read_after_final_validation_uses_inspected_snapshot(self):
        original = self.file.read_bytes()
        item = self.descriptor()
        native_send = self.rt.send
        def swap_then_send(server, pane_id, text):
            # Native file tools read the reference after Airship's last check.
            self.file.write_bytes(b'replaced after validation')
            native_send(server, pane_id, text)
        with mock.patch.object(self.rt, 'send', side_effect=swap_then_send):
            result = delivery.send(self.ctx, self.u.name, 'Read', attachments=[item])
        self.assertEqual(result['result'], 'sent')
        receipt = state.get(self.u.name)['attachment_receipts'][-1]
        reference = receipt['attachments'][0]['host_path']
        self.assertIn(json.dumps(reference), self.server.sent[-1][1])
        self.assertEqual(Path(reference).read_bytes(), original)

    def test_selection_symlink_is_supported_and_snapshot_names_do_not_collide(self):
        link = Path(self.temp.name) / 'selected.md'
        link.symlink_to(self.file)
        item = self.descriptor(link)
        self.assertEqual(item['name'], link.name)
        items = attachments._validated('fake', [item, item], snapshot=True)
        self.assertEqual(len({x['host_path'] for x in items}), 2)
        self.assertEqual([Path(x['host_path']).read_bytes() for x in items], [self.file.read_bytes()] * 2)

    def test_broken_or_looping_selection_links_are_usage_errors(self):
        link = Path(self.temp.name) / 'selected.md'
        link.symlink_to(link.parent / 'missing.md')
        self.assertError('attachment_source_missing', attachments._inspect, str(link))
        link.unlink()
        link.symlink_to(link)
        self.assertError('attachment_source_missing', attachments._inspect, str(link))

    def test_replacements_at_open_are_rejected_without_reading_or_blocking(self):
        selected = Path(self.temp.name) / 'selected.md'
        original_open = os.open
        for replacement in ('file', 'symlink', 'directory', 'fifo'):
            with self.subTest(replacement=replacement):
                selected.write_text('selected')
                resolved = selected.resolve()
                swapped = False
                opened = []
                def swap_then_open(path, flags, *args, **kwargs):
                    nonlocal swapped
                    if Path(path) == resolved:
                        swapped = True
                        selected.unlink()
                        if replacement == 'symlink': selected.symlink_to(self.file)
                        elif replacement == 'directory': selected.mkdir()
                        elif replacement == 'fifo': os.mkfifo(selected)
                        else: selected.write_text('replaced')
                    fd = original_open(path, flags, *args, **kwargs)
                    if Path(path) == resolved:
                        opened.append(fd)
                    return fd
                snapshot = io.BytesIO()
                with mock.patch.object(os, 'open', side_effect=swap_then_open):
                    with self.assertRaises(errors.AirshipError) as caught:
                        attachments._inspect(str(selected), snapshot=snapshot)
                self.assertTrue(swapped)
                self.assertIn(caught.exception.code, ('attachment_changed', 'attachment_type_unsupported', 'attachment_source_missing'))
                self.assertEqual(snapshot.getvalue(), b'')
                for fd in opened:
                    with self.assertRaises(OSError):
                        os.fstat(fd)
                if replacement == 'directory': selected.rmdir()
                else: selected.unlink()

    def test_same_size_in_place_edit_during_inspection_is_refused(self):
        original_fstat = os.fstat
        calls = 0
        def edit_before_final_stat(fd):
            nonlocal calls
            calls += 1
            if calls == 2:
                before = self.file.stat()
                self.file.write_bytes(b'x' * before.st_size)
                os.utime(self.file, ns=(before.st_atime_ns, before.st_mtime_ns + 1_000_000_000))
            return original_fstat(fd)
        with mock.patch.object(os, 'fstat', side_effect=edit_before_final_stat):
            self.assertError('attachment_changed', attachments._inspect, str(self.file), snapshot=io.BytesIO())
