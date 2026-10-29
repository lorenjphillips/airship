"""Upgrade real stub panes on disposable sockets; native services stay simulated."""
import hashlib
import io
import json
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock
import zipfile

from airship import config, paths, store, util
from airship.context import Ctx
from airship.host import procs, scheduler, server, tmux
from airship.install import _wrapper, hosts
from airship.model import Caller, Envelope


@unittest.skipUnless(shutil.which("tmux"), "requires disposable tmux")
class LiveDeploy(unittest.TestCase):
    watchdog_seconds = 60

    @classmethod
    def setUpClass(cls):
        cls.artifacts = tempfile.TemporaryDirectory(prefix="airship-deploy-artifacts-")
        cls.addClassCleanup(cls.artifacts.cleanup)
        archive = Path(cls.artifacts.name) / "airship.pyz"
        builder = Path(__file__).resolve().parents[2] / "packaging/build_zipapp.py"
        result = subprocess.run([sys.executable, str(builder), "--out", str(archive)],
                                stdin=subprocess.DEVNULL, capture_output=True, timeout=30)
        assert result.returncode == 0, result.stderr
        cls.original = archive.read_bytes()
        upgraded = io.BytesIO(cls.original)
        with zipfile.ZipFile(upgraded, "a") as bundle:
            bundle.writestr("upgrade-fixture.txt", "new archive\n")
        cls.upgraded = upgraded.getvalue()

    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="as-deploy-", dir="/tmp")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.enterContext(mock.patch.dict(os.environ, {
            "HOME": str(self.root), "AIRSHIP_HOME": str(self.root / ".airship"),
            "AIRSHIP_TMUX_SOCKET": str(self.root / "tmux.sock"),
            "CLAUDE_CONFIG_DIR": str(self.root / ".claude"),
            "CODEX_HOME": str(self.root / ".codex"), "TMUX": "", "TMUX_PANE": "",
        }))
        paths.ensure_layout()
        store.write_bytes(paths.zipapp(), self.original, mode=0o755)
        store.write_text(paths.bin_wrapper(), _wrapper(sys.executable, paths.zipapp()), mode=0o755)
        cfg = config.Config(raw={"version": 1, "self": "box", "framework": "default",
            "hosts": {"box": {"min_free_pct": 0, "min_disk_gb": 0}},
            "tmux": {"watch": []}, "notify": {"desktop": False}})
        config.save(cfg)
        self.cli("init", "--no-scheduler")
        self.srv = tmux.managed()
        self.addCleanup(self.drain_helpers)
        self.addCleanup(tmux._invoke, self.srv._sock, ["kill-server"])
        self.cli("start", "worker", "--role", "orchestrator", "--idle", "--runtime", "stub", "--cwd", str(self.root))
        self.eventually(lambda: (store.read_json(paths.unit_state("worker"), {}).get("state") == "idle"))
        self.saved = store.read_json(paths.unit_state("worker"))
        self.pid = next(p["pid"] for p in procs.proc_tree(self.saved["pane_pid"], procs.proc_table())
                        if "_stub-tui" in p["args"])
        self.server_pid = server.status()["pid"]
        self.files = {p: p.read_bytes() for p in paths.unit_dir("worker").iterdir()
                      if p.name in ("launch.sh", "settings.json", "brief.md", "spec.json")}
        self.plugins = {p: p.read_bytes() for p in (paths.state_dir() / "plugins").rglob("*") if p.is_file()}
        self.assertTrue(self.plugins, "the live unit must actually load framework skills")

    def cli(self, *argv, env=None):
        result = subprocess.run([str(paths.bin_wrapper()), *argv, "--json"],
            env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=20)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        return json.loads(result.stdout)

    def eventually(self, predicate):
        end = time.monotonic() + 8
        while time.monotonic() < end:
            if predicate():
                return
            time.sleep(.05)
        self.fail("stub did not reach the expected state")

    def drain_helpers(self):
        # SessionEnd hooks may outlive the PTY. Drain only this test's processes
        # before TemporaryDirectory removes files those hooks can still write.
        for _ in range(20):
            owned = [p["pid"] for p in procs.proc_table()
                     if str(self.root) + "/" in p["args"] and p["pid"] != os.getpid()]
            if not owned:
                return
            procs.kill_pids(owned, grace=.1)
            time.sleep(.05)
        self.fail("disposable deploy helpers did not stop")

    def assert_survived(self):
        self.assertTrue(procs.pid_alive(self.pid))
        self.assertEqual(server.status()["pid"], self.server_pid)
        current = store.read_json(paths.unit_state("worker"))
        for key in ("pane_pid", "launch_id", "session_id", "started", "ended_at"):
            self.assertEqual(current.get(key), self.saved.get(key), key)
        for p, content in {**self.files, **self.plugins}.items():
            self.assertEqual(p.read_bytes(), content, p.name)
        self.assertEqual(paths.zipapp().read_bytes(), self.upgraded)
        self.cli("send", "worker", "--text", "@reply survived")
        self.eventually(lambda: store.read_json(paths.unit_dir("worker") / "stub-state.json", {}).get("last_message") == "survived")

    def test_deploy_and_host_init_preserve_live_process_and_defer_services(self):
        label = scheduler.platform.LEGACY_BUNDLE_PREFIXES[0] + ".tmux"
        legacy = self.root / "Library/LaunchAgents" / (label + ".plist")
        legacy.parent.mkdir(parents=True)
        legacy.write_bytes(plistlib.dumps({"Label": label, "ProgramArguments": ["tmux", "-D"]}))
        scheduler._record({"kind": "launchd", "purpose": "tmux", "owner": "launchd",
            "socket": self.srv.socket_path, "label": label, "path": str(legacy),
            "digest": util.sha256_file(legacy)})
        server._save(self.srv, hosted_by="launchd", pid=self.server_pid)
        calls = []
        def runner(argv, **kwargs):
            if argv[0] in ("launchctl", "systemctl", "crontab"):
                calls.append(argv)
                return util.Proc(0, "", "")
            return util._system_run(argv, **kwargs)
        cfg = config.load()
        ctx = Ctx(cfg=cfg, host_id="box")
        ctx.set("caller", Caller(host="box"))
        with mock.patch.object(util, "_runner", runner), \
             mock.patch.object(config, "_test_services_disabled", return_value=False), \
             mock.patch.object(hosts, "_archive", return_value=self.upgraded):
            self.assertTrue(hosts.deploy(ctx, "box")["ok"])
            # Exercise the same init entrypoint used on workers too.
            self.cli("init", "--host-mode", "--no-scheduler")
        self.assertTrue(all(a[0] == "launchctl" and a[1] == "bootstrap" and ".tick" in a[-1]
                            for a in calls), "deploy may register ticks, but must never unload the live tmux service")
        self.assertTrue(legacy.exists())
        self.assertTrue(server.status()["services_pending"])
        status = self.cli("status")["data"]["hosts"][0]
        self.assertTrue(status["tmux"]["server"]["services_pending"])
        self.assert_survived()
        self.cli("tick", "--fast")
        self.cli("tick")
        self.assertTrue(procs.pid_alive(self.pid))

    def test_remote_bootstrap_and_worker_init_preserve_busy_process(self):
        worker_env = dict(os.environ)
        wrapper = paths.bin_wrapper()
        paths.config_file().unlink()
        controller = self.root / "controller"
        controller.mkdir()
        cfg = config.Config(raw={"version": 1, "self": "desk", "framework": "none",
            "hosts": {"desk": {}, "box": {"ssh": "fixture", "min_free_pct": 0, "min_disk_gb": 0}},
            "tmux": {"watch": []}, "notify": {"desktop": False}})
        ctx = Ctx(cfg=cfg, host_id="desk")
        ctx.set("caller", Caller(host="desk"))
        def bootstrap(cfg, hid, command, payload=b""):
            result = subprocess.run(["/bin/sh", "-c", command], env=worker_env,
                input=payload, capture_output=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)
            return result.stdout
        def remote(cfg, hid, argv, **kwargs):
            payload = kwargs.get("input")
            result = subprocess.run([str(wrapper), *argv, "--json"], env=worker_env,
                input=payload, stdin=None if payload is not None else subprocess.DEVNULL,
                capture_output=True, text=isinstance(payload, str), timeout=25)
            self.assertEqual(result.returncode, 0, result.stdout)
            return Envelope.from_json(json.loads(result.stdout))
        started = time.monotonic()
        self.cli("send", "worker", "--text", "@busy 4")
        self.eventually(lambda: store.read_json(paths.unit_dir("worker") / "stub-state.json", {}).get("status") == "busy")
        with mock.patch.dict(os.environ, {"HOME": str(controller), "AIRSHIP_HOME": str(controller / ".airship")}), \
             mock.patch.object(hosts, "_archive", return_value=self.upgraded), \
             mock.patch.object(hosts, "_bootstrap", side_effect=bootstrap), \
             mock.patch("airship.transport.call", side_effect=remote):
            config.save(cfg)
            self.assertTrue(hosts.deploy(ctx, "box")["ok"])
        self.eventually(lambda: store.read_json(paths.unit_dir("worker") / "stub-state.json", {}).get("status") == "idle")
        self.assertGreaterEqual(time.monotonic() - started, 4)
        self.assert_survived()

    def test_shell_installer_preserves_live_process(self):
        release = self.root / "release"
        release.mkdir()
        (release / "airship.pyz").write_bytes(self.upgraded)
        (release / "SHA256SUMS").write_text(hashlib.sha256(self.upgraded).hexdigest() + "  airship.pyz\n")
        installer = Path(__file__).resolve().parents[2] / "install.sh"
        result = subprocess.run(["/bin/sh", str(installer), "--from", str(release),
            "--python", sys.executable, "--no-scheduler"], stdin=subprocess.DEVNULL,
            capture_output=True, timeout=20)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_survived()

    def test_changed_tick_jobs_reload_while_unit_stays_live(self):
        calls = []
        def runner(argv, **kwargs):
            if argv[0] in ("launchctl", "systemctl", "crontab"):
                calls.append(argv)
                return util.Proc(0, "", "")
            return util._system_run(argv, **kwargs)
        with mock.patch.object(util, "_runner", runner), mock.patch.object(scheduler, "backend", return_value="launchd"):
            scheduler.install({60: [*paths.self_argv(), "tick", "--fast"], 600: [*paths.self_argv(), "tick"]})
            calls.clear()
            scheduler.install({30: [*paths.self_argv(), "tick", "--fast"], 1200: [*paths.self_argv(), "tick"]})
        self.assertEqual(len([a for a in calls if a[1] == "bootout"]), 2)
        self.assertTrue(all(".tick" in a[-1] for a in calls))
        self.assertFalse(store.read_json(paths.install_file())["scheduler_pending"])
        store.write_bytes(paths.zipapp(), self.upgraded, mode=0o755)
        self.assert_survived()
