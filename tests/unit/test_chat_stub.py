"""CLI chat flow on a real stub TUI, disposable home and explicit socket."""
import json
import os
from pathlib import Path
import secrets
import shutil
import subprocess
import sys
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[2]


@unittest.skipUnless(shutil.which('tmux'), 'requires disposable tmux')
class ChatStubTests(unittest.TestCase):
    def test_interrupt_queue_and_same_session_continue(self):
        with tempfile.TemporaryDirectory(prefix='airship-chat-') as temporary:
            home = Path(temporary) / '.airship'
            home.mkdir()
            socket = 'airship-test-' + secrets.token_hex(8)
            (home / 'config.json').write_text(json.dumps({'self': 'local', 'framework': 'none',
                'hosts': {'local': {'slots': 2}}, 'tmux': {'socket': socket, 'watch': []}}))
            env = {k: v for k, v in os.environ.items() if not k.startswith('AIRSHIP_') and k not in ('TMUX', 'TMUX_PANE', 'CLAUDE_CONFIG_DIR', 'CODEX_HOME')}
            env.update(HOME=temporary, AIRSHIP_HOME=str(home), AIRSHIP_TEST='1', AIRSHIP_TEST_NO_SERVICES='1', AIRSHIP_TMUX_SOCKET=socket,
                       CLAUDE_CONFIG_DIR=str(Path(temporary) / '.claude'), CODEX_HOME=str(Path(temporary) / '.codex'))
            def run(*args, code=None):
                result = subprocess.run([sys.executable, '-m', 'airship', *args, '--json'], env=env, cwd=ROOT,
                                        stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=35)
                reply = json.loads(result.stdout.splitlines()[-1])
                if code:
                    self.assertEqual(reply.get('error', {}).get('code'), code, reply)
                else:
                    self.assertEqual(result.returncode, 0, reply)
                return reply.get('data')
            def read(name):
                return json.loads((home / name).read_text())
            def until(predicate):
                end = time.monotonic() + 10
                while time.monotonic() < end:
                    if predicate(): return
                    time.sleep(.05)
                self.fail('stub state did not settle')
            try:
                run('init', '--no-scheduler', '--framework', 'none')
                run('start', 'worker', '--runtime', 'stub', '--idle', '--cwd', temporary)
                run('wait', 'worker', '--until', 'ready', '--timeout', '10s')
                before = read('state/worker.json')
                self.assertEqual(run('interrupt', 'worker')['result'], 'not_working')
                run('send', 'worker', '--text', '@busy 30')
                until(lambda: read('units/worker/stub-state.json')['status'] == 'busy')
                first = run('send', 'worker', '--text', 'first', '--queue')
                second = run('send', 'worker', '--text', 'second', '--queue')
                snapshot = run('queue', 'ls', 'worker')
                self.assertEqual([m['id'] for m in snapshot['messages']], [first['message_id'], second['message_id']])
                edited = run('queue', 'edit', 'worker', first['message_id'], '--revision', str(snapshot['revision']), '--text', 'edited first')
                run('queue', 'cancel', 'worker', second['message_id'], '--revision', str(snapshot['revision']), code='queue_changed')
                ordered = run('queue', 'reorder', 'worker', second['message_id'], first['message_id'], '--revision', str(edited['revision']))
                self.assertEqual(ordered['messages'][0]['id'], second['message_id'])
                began = time.monotonic()
                self.assertEqual(run('interrupt', 'worker')['result'], 'interrupted')
                self.assertLess(time.monotonic() - began, 15)
                after = read('state/worker.json')
                self.assertEqual([after[k] for k in ('session_id', 'pane_id', 'pane_pid')], [before[k] for k in ('session_id', 'pane_id', 'pane_pid')])
                run('wait', 'worker', '--until', 'ready', '--timeout', '10s')
                for _ in range(3):
                    run('tick', '--fast')
                    if not read('state/worker.json').get('outbox'): break
                    run('wait', 'worker', '--until', 'ready', '--timeout', '10s')
                delivered = run('queue', 'ls', 'worker')
                self.assertEqual([m['status'] for m in delivered['messages']], ['delivered', 'delivered'])
                self.assertEqual([m['text'] for m in delivered['messages']], ['second', 'edited first'])
                received = [json.loads(line)['text'] for line in (home / 'units/worker/stub-received.jsonl').read_text().splitlines()]
                self.assertEqual(received[-3:], ['@busy 30', 'second', 'edited first'])
                self.assertEqual(received.count('second'), 1)
                self.assertEqual(received.count('edited first'), 1)
                run('queue', 'cancel', 'worker', first['message_id'], '--revision', str(delivered['revision']), code='queue_delivering')
                run('send', 'worker', '--text', 'continue')
                self.assertEqual(read('state/worker.json')['session_id'], before['session_id'])
            finally:
                subprocess.run(['tmux', '-L', socket, 'kill-server'], env=env, stdin=subprocess.DEVNULL, capture_output=True, timeout=5)
