"""Controller file inputs must reach the worker as content, not local paths."""
import os
from pathlib import Path
from unittest import mock

from airship import config, transport
from airship.cli import main
from airship.core import units
from airship.framework.model import Framework
from airship.model import Caller, Envelope, Unit
from tests.unit.test_config_install_config import HomeTest


class TestRemotePromptFile(HomeTest):
    def setUp(self):
        super().setUp()
        self.controller_dir = self.root / "controller"
        self.worker_dir = self.root / "worker"
        self.controller_dir.mkdir()
        self.worker_dir.mkdir()
        previous = Path.cwd()
        os.chdir(self.controller_dir)
        self.addCleanup(os.chdir, previous)
        self.worker_cfg = config.Config(raw={"self": "box-a", "framework": "none",
                                            "hosts": {"box-a": {}}})
        self.received = []

    def dispatch(self, *argv):
        return main.dispatch(list(argv), {"cfg": self.cfg, "host_id": "desk",
                                          "caller": Caller(host="desk"), "fw": Framework.none()})

    def remote_call(self, cfg, host, argv, **kw):
        self.assertEqual(host, "box-a")
        previous = Path.cwd()
        try:
            os.chdir(self.worker_dir)
            with mock.patch.dict(os.environ, {"HOME": str(self.worker_dir),
                                               "AIRSHIP_HOME": str(self.worker_dir / "airship"),
                                               "AIRSHIP_FORWARDED": "1"}):
                return main.dispatch(argv, {"cfg": self.worker_cfg, "host_id": "box-a",
                                            "caller": Caller(host="desk"), "fw": Framework.none()})
        finally:
            os.chdir(previous)

    def launch(self, ctx, spec, resume, prompt, **_):
        goal = prompt if prompt is not None else spec.prompt
        if goal is None and spec.prompt_file:
            goal = units._read_prompt(spec.prompt_file)
        self.received.append(goal)
        return Unit(name=spec.name, host=ctx.host_id, runtime=spec.runtime)

    def test_explicit_and_auto_hosts_receive_the_controller_prompt(self):
        content = "Read 'quoted' text, $HOME and \\ literally.\nKeep this line too: ☂\n"
        (self.controller_dir / "task.md").write_text(content, encoding="utf-8")
        (self.worker_dir / "task.md").write_text("unrelated worker file", encoding="utf-8")
        with mock.patch.object(transport, "call", side_effect=self.remote_call), \
                mock.patch("airship.core.placement.place", return_value="box-a"), \
                mock.patch.object(units, "_launch", side_effect=self.launch):
            for host in ("box-a", "auto"):
                with self.subTest(host=host):
                    env = self.dispatch("start", "worker", "--host", host,
                                        "--runtime", "stub", "--prompt-file", "task.md")
                    self.assertTrue(env.ok, env.error)
                    self.assertEqual(env.data["unit"]["host"], "box-a")
                    self.assertEqual(self.received[-1], content)

    def test_missing_or_invalid_controller_prompt_never_contacts_the_worker(self):
        (self.worker_dir / "task.md").write_text("worker-only file", encoding="utf-8")
        (self.controller_dir / "invalid.md").write_bytes(b"\xff")
        with mock.patch.object(transport, "call", return_value=Envelope("start", "box-a", data={})) as contacted:
            for file in ("task.md", "invalid.md"):
                with self.subTest(file=file):
                    env = self.dispatch("start", "worker", "--host", "box-a",
                                        "--runtime", "stub", "--prompt-file", file)
                    self.assertFalse(env.ok)
                    self.assertEqual((env.exit_code, env.error["code"]), (2, "invalid_value"))
            contacted.assert_not_called()

    def test_option_like_and_empty_prompt_files_reach_the_worker_verbatim(self):
        with mock.patch.object(transport, "call", side_effect=self.remote_call), \
                mock.patch.object(units, "_launch", side_effect=self.launch):
            for content in ("--help", ""):
                with self.subTest(content=content):
                    (self.controller_dir / "task.md").write_text(content, encoding="utf-8")
                    env = self.dispatch("start", "worker", "--host", "box-a",
                                        "--runtime", "stub", "--prompt-file", "task.md")
                    self.assertTrue(env.ok, env.error)
                    self.assertEqual(self.received[-1], content)
