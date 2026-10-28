"""Exercise the real setup controls with synthetic previews and inspect CLI traces."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

APP = Path(__file__).resolve().parents[1]


class HostSetupPreviewTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        result = subprocess.run(['swift', 'build', '--show-bin-path'], cwd=APP, capture_output=True, text=True, timeout=60)
        cls.binary = Path(result.stdout.strip()) / 'Airship'
        if result.returncode or not cls.binary.is_file():
            raise unittest.SkipTest('Build the app before running mock setup controls')

    def trace(self, screen, keys):
        with tempfile.TemporaryDirectory(prefix='airship-host-preview-') as tmp:
            snapshot = Path(tmp) / 'screen.png'
            env = {**os.environ, 'HOME': tmp, 'CFFIXED_USER_HOME': tmp, 'AIRSHIP_HOME': tmp + '/.airship',
                   'AIRSHIP_MOCK': '1', 'AIRSHIP_PREVIEW': '1', 'AIRSHIP_PREVIEW_SCREEN': screen,
                   'AIRSHIP_PREVIEW_TRACE': '1', 'AIRSHIP_APPEARANCE': 'dark', 'AIRSHIP_SIZE': 'small',
                   'AIRSHIP_KEYS': keys, 'AIRSHIP_SNAPSHOT': str(snapshot)}
            result = subprocess.run([str(self.binary)], cwd=APP, env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=45)
            self.assertEqual(result.returncode, 0, result.stderr[-2000:])
            trace = json.loads(snapshot.with_suffix('.json').read_text())
        calls = trace['mockCalls']
        self.assertFalse(any(a[0] in ('start', 'stop', 'ssh') or a[:2] in (['host', 'add'], ['host', 'deploy'], ['host', 'approve']) for a in calls), calls)
        return calls

    def test_start_claude_reads_brief_without_starting_session(self):
        self.assertIn(['host', 'setup-prompt', '--runtime', 'claude', '--json'], self.trace('add-host', 'cmd+return'))

    def test_start_codex_preserves_target_hint(self):
        self.assertIn(['host', 'setup-prompt', '--runtime', 'codex', '--json', '--', 'box-b'], self.trace('add-host-codex', 'cmd+return'))

    def test_manual_add_is_inert_in_mock(self):
        calls = self.trace('add-host-manual', 'cmd+return')
        self.assertFalse(any(a[:2] == ['host', 'setup-prompt'] for a in calls))

    def test_health_recheck_uses_cli(self):
        self.assertIn(['host', 'check', 'box-b', '--json'], self.trace('add-host-health', 'cmd+r'))


if __name__ == '__main__':
    unittest.main()
