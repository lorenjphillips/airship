"""Compile and exercise durable draft state without XCTest or a runtime."""
from pathlib import Path
import subprocess
import tempfile
import unittest

APP = Path(__file__).resolve().parents[1]


class DraftTests(unittest.TestCase):
    def test_durable_conversation_state(self):
        with tempfile.TemporaryDirectory(prefix='airship-drafts-') as temp:
            executable = Path(temp) / 'drafts'
            sources = [APP / 'Sources/Airship/Model.swift', APP / 'Sources/Airship/ConversationDrafts.swift', APP / 'Tests/DraftHarness.swift']
            result = subprocess.run(['lockf', str(Path.home() / 'airship-swift.lock'), 'nice', '-n', '10', 'swiftc', '-swift-version', '5', *map(str, sources), '-o', str(executable)],
                                    stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=600)
            self.assertEqual(result.returncode, 0, result.stderr)
            result = subprocess.run([str(executable)], stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn('checks passed', result.stdout)
            print(result.stdout.strip())


if __name__ == '__main__': unittest.main()
