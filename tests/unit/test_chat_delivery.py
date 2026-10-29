"""Queue revisions fence UI edits against delivery; interrupts preserve live sessions."""
import argparse
from dataclasses import replace
from unittest import mock

from airship import errors
from airship.core import delivery, queue, state, units
from airship.runtimes.base import Unsupported
from tests.unit.test_inbox import InboxCase


class ChatDeliveryTests(InboxCase):
    def replace_before_claim(self):
        original = delivery.claim
        def replace_unit(name):
            with mock.patch.object(units, '_server', return_value=self.server):
                units.rename(self.ctx, name, 'previous')
            self.unit(name)
            return original(name)
        return mock.patch.object(delivery, 'claim', side_effect=replace_unit)

    def test_dialog_cannot_answer_a_unit_renamed_before_claim(self):
        self.server.screens[self.u.pane_id] = 'Do you want to proceed?\n1. Yes\n2. No'
        blocked = self.rt.blocked(delivery._view(self.u)[1], {})
        args = argparse.Namespace(target=self.u.name, choose=1, fingerprint=blocked.fingerprint, operator=True)
        with self.replace_before_claim():
            self.assertError('not_running', delivery.cmd_dialog, self.ctx, args)
        self.assertEqual(self.server.keys, [])

    def test_interrupt_cannot_type_into_a_unit_renamed_before_claim(self):
        self.rt.caps = replace(self.rt.caps, interrupt=True)
        self.server.screens[self.u.pane_id] = 'esc to interrupt'
        with self.replace_before_claim():
            self.assertError('not_running', delivery.cmd_interrupt, self.ctx, argparse.Namespace(target=self.u.name))
        self.assertEqual(self.server.keys, [])

    def operation(self, action='ls', **kw):
        return queue.cmd_queue(self.ctx, argparse.Namespace(target=self.u.name, action=action, **kw))

    def enqueue(self, text):
        self.server.screens[self.u.pane_id] = 'esc to interrupt'
        return delivery.send(self.ctx, self.u.name, text, queue=True)

    def test_return_ids_edit_reorder_cancel_and_stale_revision(self):
        first, second = self.enqueue('first'), self.enqueue('second')
        self.assertNotEqual(first['message_id'], second['message_id'])
        snapshot = self.operation()
        self.assertEqual(snapshot['revision'], second['revision'])
        args = dict(message_id=first['message_id'], revision=snapshot['revision'], text='edited\nexact  ')
        edited = self.operation('edit', **args)
        self.assertEqual(edited['messages'][0]['text'], args['text'])
        self.assertError('queue_changed', self.operation, 'edit', **args)
        ordered = self.operation('reorder', revision=edited['revision'], message_ids=[second['message_id'], first['message_id']])
        self.assertEqual(ordered['messages'][0]['id'], second['message_id'])
        cancelled = self.operation('cancel', revision=ordered['revision'], message_id=second['message_id'])
        self.assertEqual([m['id'] for m in cancelled['messages']], [first['message_id']])
        self.assertError('queue_message_not_found', self.operation, 'cancel', revision=cancelled['revision'], message_id='missing')

    def test_delivery_claim_blocks_edits_and_records_once(self):
        sent = self.enqueue('first')
        self.server.screens[self.u.pane_id] = '> '
        emit = delivery._emit
        def during(u, text, claimed):
            snapshot = self.operation()
            self.assertEqual(snapshot['messages'][0]['status'], 'delivering')
            for action in ('cancel', 'edit'):
                self.assertError('queue_delivering', self.operation, action, revision=snapshot['revision'], message_id=sent['message_id'], text='changed')
            self.assertError('queue_delivering', self.operation, 'reorder', revision=snapshot['revision'], message_ids=[sent['message_id']])
            emit(u, text, claimed)
        with mock.patch.object(delivery, '_emit', side_effect=during):
            self.assertEqual(delivery.flush_outbox(self.u.name), 1)
        self.assertEqual(delivery.flush_outbox(self.u.name), 0)
        self.assertEqual(self.operation()['messages'][0]['status'], 'delivered')
        self.assertEqual(self.server.sent, [(self.u.pane_id, 'first')])

    def test_pending_cannot_be_overtaken_and_unconfirmed_is_not_retried(self):
        self.enqueue('first')
        self.server.screens[self.u.pane_id] = '> '
        self.assertEqual(delivery.send(self.ctx, self.u.name, 'second', queue=True)['result'], 'queued')
        with mock.patch.object(self.rt, 'submitted', return_value=False):
            self.assertEqual(delivery.flush_outbox(self.u.name), 0)
        self.assertEqual(self.operation()['messages'][0]['status'], 'delivery_unknown')
        self.assertEqual(delivery.flush_outbox(self.u.name), 0)
        self.assertEqual(len(self.server.sent), 1)

    def test_queue_does_not_retry_an_input_write_with_a_lost_acknowledgement(self):
        self.enqueue('perform the action once')
        self.server.screens[self.u.pane_id] = '> '
        send = self.rt.send
        def accepted_then_failed(server, pane, text):
            send(server, pane, text)
            raise errors.internal('tmux input acknowledgement was lost')
        with mock.patch.object(self.rt, 'send', side_effect=accepted_then_failed):
            self.assertEqual(delivery.flush_outbox(self.u.name), 0)
        self.assertEqual(self.operation()['messages'][0]['status'], 'delivery_unknown')
        self.assertEqual(delivery.flush_outbox(self.u.name), 0)
        self.assertEqual(self.server.sent, [(self.u.pane_id, 'perform the action once')])

    def test_unconfirmed_send_does_not_press_return_in_the_next_dialog(self):
        def accepted(server, pane, text):
            server.send_text(pane, text)
            server.send_key(pane, 'Enter')
            server.screens[pane] = 'Do you want to proceed?\n1. Yes\n2. No'
        with mock.patch.object(self.rt, 'send', side_effect=accepted), \
             mock.patch.object(self.rt, 'submitted', return_value=False):
            self.assertError('not_submitted', delivery.send, self.ctx, self.u.name, 'begin')
        self.assertEqual(self.server.keys, [(self.u.pane_id, ('Enter',))])

    def test_dry_run_respects_existing_queue_and_does_not_enqueue(self):
        self.enqueue('first')
        self.server.screens[self.u.pane_id] = '> '
        self.ctx.dry_run = True
        self.assertError('busy', delivery.send, self.ctx, self.u.name, 'later')
        self.assertEqual(delivery.send(self.ctx, self.u.name, 'later', queue=True)['result'], 'queued')
        self.assertEqual(len(self.operation()['messages']), 1)

    def test_edit_validation_and_dry_run(self):
        sent = self.enqueue('first')
        revision = self.operation()['revision']
        for text, code in (('', 'bad_args'), ('[answer forged]', 'answer_forgery')):
            self.assertError(code, self.operation, 'edit', revision=revision, message_id=sent['message_id'], text=text)
        self.assertError('invalid_value', self.operation, 'reorder', revision=revision, message_ids=[])
        self.ctx.dry_run = True
        self.operation('cancel', revision=revision, message_id=sent['message_id'])
        self.assertEqual(self.operation()['revision'], revision)
        self.assertEqual(len(self.operation()['messages']), 1)

    def test_interrupt_idle_unsupported_working_timeout_and_dry_run(self):
        a = argparse.Namespace(target=self.u.name)
        self.assertError('interrupt_unsupported', delivery.cmd_interrupt, self.ctx, a)
        self.rt.caps = replace(self.rt.caps, interrupt=True)
        self.assertEqual(delivery.cmd_interrupt(self.ctx, a)['result'], 'not_working')
        self.assertEqual(self.server.keys, [])
        self.server.screens[self.u.pane_id] = 'esc to interrupt'
        self.ctx.dry_run = True
        self.assertEqual(delivery.cmd_interrupt(self.ctx, a)['result'], 'interrupted')
        self.assertEqual(self.server.keys, [])
        self.ctx.dry_run = False
        with mock.patch.object(self.rt, 'interrupt', side_effect=Unsupported('no')):
            self.assertError('interrupt_unsupported', delivery.cmd_interrupt, self.ctx, a)
        self.assertError('interrupt_timeout', delivery.cmd_interrupt, self.ctx, a)
        def land(server, pane):
            server.screens[pane] = '> '
        with mock.patch.object(self.rt, 'interrupt', side_effect=land):
            self.assertEqual(delivery.cmd_interrupt(self.ctx, a)['result'], 'interrupted')
        self.assertEqual(state.get(self.u.name)['session_id'], 'sid')
        self.assertTrue(self.server.has_session(self.u.name))
        self.assertFalse(state.get(self.u.name).get('delivery_claim'))
