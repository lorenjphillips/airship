"""Synthetic files, fake panes and in-process transport; no native runtime or host IO."""
import argparse
import io
import json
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
                             {'cfg': self.cfg, 'host_id': 'local', 'caller': self.ctx.caller})

    def test_send_stages_files_and_returns_descriptors_and_native_text(self):
        result = self.cli('--attach', str(self.file), '--attach', str(self.image))
        self.assertTrue(result.ok, result.error)
        self.assertEqual([x['kind'] for x in result.data['attachments']], ['file', 'image'])
        self.assertEqual(result.data['attachments'][0]['host_path'], str(self.file))
        self.assertEqual(self.server.sent[0][1], self.rt.attachment_text('Read these', result.data['attachments']))
        self.assertFalse((Path(self.temp.name) / 'uploads').exists())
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
