"""Exercise production chat routing in synthetic windows; no real CLI or runtime."""
import unittest
import test_composer_commands as composer_tests


class ChatControlTests(unittest.TestCase):
    def trace(self, screen, keys=''):
        return composer_tests.ComposerCommandsTests().trace(screen, keys)

    def test_switch_restores_the_matching_draft_and_slash_dismissal(self):
        first = self.trace('chat-draft-a')
        second = self.trace('chat-draft-b')
        self.assertEqual(first['terminal'], 'planner')
        self.assertEqual(first['chatDraft'], '/review-changes docs/')
        self.assertEqual(first['slashDismissed'], first['chatDraft'])
        self.assertEqual(second['terminal'], 'build-auth')
        self.assertEqual(second['chatDraft'], 'Check the retry tests before changing the implementation.')

    def test_interrupt_is_one_cli_action_and_preserves_the_composer(self):
        for screen in ('chat-interrupt-working', 'chat-interrupt-failed'):
            with self.subTest(screen=screen):
                trace = self.trace(screen, 'cmd+shift+l,t:Keep this draft,ctrl+shift+cmd+.')
                calls = [call for call in trace['mockCalls'] if call and call[0] == 'interrupt']
                self.assertEqual(len(calls), 1)
                self.assertEqual(calls[0][1], 'planner')
                self.assertEqual(calls[0][calls[0].index('--host') + 1], 'studio')
                self.assertEqual(trace['chatDraft'], 'Keep this draft')
                self.assertFalse(trace['terminalMode'])
                self.assertFalse(any(call and call[0] == 'send' for call in trace['mockCalls']))

    def test_working_send_uses_queue_once(self):
        trace = self.trace('chat-queue-3', 'cmd+shift+l,return')
        sends = [call for call in trace['mockCalls'] if call and call[0] == 'send']
        self.assertEqual(len(sends), 1)
        self.assertIn('--queue', sends[0])
        self.assertEqual(sends[0][sends[0].index('--text') + 1], 'Then review the remaining changes.')
        self.assertEqual(trace['chatDraft'], '')

    def test_historical_context_keeps_live_turn_controls_inert(self):
        trace = self.trace('chat-find-context', 'ctrl+shift+cmd+.,cmd+return')
        self.assertEqual(trace['chatDraft'], 'Keep the live conversation draft.')
        self.assertTrue(trace['findOpen'])
        self.assertFalse(trace['terminalMode'])
        self.assertFalse(any(call and call[0] in {'interrupt', 'send', 'queue'} for call in trace['mockCalls']))


if __name__ == '__main__': unittest.main()
