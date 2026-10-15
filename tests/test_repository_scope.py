"""Keep marketing website deployment source out of the product repository."""
import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


class TestRepositoryScope(unittest.TestCase):
    def test_website_deployment_is_not_tracked(self):
        result = subprocess.run(
            ["git", "ls-files", "--", "site/", "wrangler.json", "wrangler.jsonc", "wrangler.toml"],
            cwd=ROOT, stdin=subprocess.DEVNULL, capture_output=True, text=True,
            check=True, timeout=10,
        )
        self.assertEqual(result.stdout.strip(), "", "Website source belongs in the separate private project")
