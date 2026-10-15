"""Release tests are opt-in; unit discovery must remain fast."""
import os
import unittest


def load_tests(loader, tests, pattern):
    if os.environ.get("AIRSHIP_E2E_RUN") != "1":
        return unittest.TestSuite()
    return loader.discover(str(__path__[0]), pattern or "test_*.py", top_level_dir=str(__import__("pathlib").Path(__file__).resolve().parents[2]))
