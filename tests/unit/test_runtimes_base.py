"""Hermetic adapter test support."""
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from airship import paths, store, util
from airship.model import PaneRow, PaneView
from airship.runtimes import base
from tests.fakes import FakeClock, FakeProcs


class _RuntimeTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        env = {"HOME": str(self.root), "AIRSHIP_HOME": str(self.root / "control"),
               "CLAUDE_CONFIG_DIR": str(self.root / "claude"), "CODEX_HOME": str(self.root / "codex"),
               "ANTHROPIC_MODEL": "", "ANTHROPIC_API_KEY": "", "OPENAI_API_KEY": "", "AIRSHIP_UNIT": "sample"}
        self.enterContext(mock.patch.dict(os.environ, env))
        self.clock = self.enterContext(FakeClock().installed())
        self.processes = self.enterContext(FakeProcs().installed())
        self.runner = self.enterContext(mock.patch.object(util, "run", return_value=util.Proc(1, "", "")))
        paths.ensure_layout()

    def pane(self, runtime="claude", frame="❯ \x1b[2mTry a task\x1b[0m", tags=None):
        row = PaneRow("airship", "/tmp/fake-socket", "sample", 0, "%1", pane_pid=900001, cwd=str(self.root), tags=tags or {})
        p = self.processes.add(900001, 1, [runtime])
        captured = mock.Mock(return_value=frame)
        return PaneView(row, [p], captured)

    def jsonl(self, path, rows):
        for row in rows:
            store.append_jsonl(path, row)
        return str(path)
