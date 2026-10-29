"""Controller naming and worker fan-out with disposable homes and simulated transport."""
import json
import contextlib
import fcntl
import os
import sys
import threading
from argparse import Namespace
from unittest import mock

from airship import config, errors, inventory, paths, store, transport, util
from airship.context import Ctx
from airship.core import status
from airship.install import doctor, hosts, init
from airship.model import Caller, Envelope
from tests.unit.test_config_install_config import HomeTest


class DogfoodHosts(HomeTest):
    def test_host_push_does_not_hold_host_lock_while_waiting_for_tick(self):
        from airship.host import scheduler
        config._apply(inventory.host_doc(self.cfg, 'desk'))
        self.cfg.raw['tick'] = {'fast_seconds': 120}
        doc = inventory.host_doc(self.cfg, 'desk')
        tick_path = paths.state_dir() / 'tick.lock'
        real_lock = store.locked
        requested = threading.Event()
        failures = []
        @contextlib.contextmanager
        def observed_lock(path):
            if path == tick_path and threading.current_thread() is not threading.main_thread():
                requested.set()
            with real_lock(path):
                yield
        def install(argv):
            with store.locked(tick_path):
                pass
        def push():
            try:
                config._apply(doc)
            except Exception as exc:
                failures.append(exc)
        with mock.patch.object(store, 'locked', side_effect=observed_lock), \
             mock.patch.object(scheduler, 'status', return_value={'installed': True}), \
             mock.patch.object(scheduler, 'install', side_effect=install):
            worker = threading.Thread(target=push)
            try:
                with real_lock(tick_path):
                    worker.start()
                    self.assertTrue(requested.wait(3))
                    # Controller migration holds tick.lock before taking host.json.lock.
                    # It must be able to take that lock while this push waits for tick.
                    with store.lock_path(paths.host_file()).open('a') as handle:
                        fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
                        fcntl.flock(handle, fcntl.LOCK_UN)
            finally:
                worker.join(3)
        self.assertFalse(worker.is_alive())
        self.assertEqual(failures, [])

    def test_fresh_init_and_host_add_save_machine_name_once(self):
        for operation in ("init", "add"):
            with self.subTest(operation=operation), mock.patch.dict(os.environ, {
                    "AIRSHIP_HOME": str(self.root / operation)}):
                ctx = Ctx(cfg=config.load(), host_id="local")
                ctx.set("caller", Caller(host="local"))
                with mock.patch.object(hosts.socket, "gethostname", return_value="Work-Desk.example"), \
                     mock.patch("airship.framework.loader.extract_builtins", return_value=[]):
                    if operation == "init":
                        init.init(ctx, scheduler=False)
                    else:
                        hosts.add(ctx, "box", "box-route", {}, deploy=False)
                saved = config.load()
                self.assertEqual(saved.self_id, "work-desk")
                self.assertNotIn("local", saved.raw["hosts"])
                self.assertEqual(ctx.host_id, "work-desk")
                with mock.patch.object(hosts.socket, "gethostname", return_value="renamed"):
                    hosts._ensure_controller_name(ctx)
                self.assertEqual(config.load().self_id, "work-desk")

    def test_deploy_all_migrates_controller_and_both_worker_documents(self):
        legacy = config.Config(raw={"self": "local", "framework": "none", "hosts": {
            "local": {"label": "Control desk"},
            "box-a": {"ssh": "route-a"}, "box-b": {"ssh": "route-b"}}})
        config.save(legacy)
        config._apply(inventory.host_doc(legacy, "local"))
        store.write_json(paths.unit_state("running"), {"name": "running", "host": "local", "pane_pid": 42})
        store.write_json(paths.history_dir() / "closed.json", {"host": "local", "session_id": "session"})
        store.write_json(paths.decisions_dir() / "question.json", {"host": "local", "asker": {"host": "local", "unit": "running"}})
        ctx = Ctx(cfg=legacy, host_id="local")
        ctx.set("caller", Caller(host="local"))
        workers = {hid: self.root / hid for hid in ("box-a", "box-b")}
        for hid, root in workers.items():
            root.mkdir()
            store.write_json(root / "home/host.json", inventory.host_doc(legacy, hid))
        def remote(cfg, hid, argv, **kwargs):
            self.assertNotEqual(hid, "local")
            with mock.patch.dict(os.environ, {"HOME": str(workers[hid]), "AIRSHIP_HOME": str(workers[hid] / "home")}):
                if argv[:2] == ["_host", "apply"]:
                    data = config._apply(json.loads(kwargs["input"]))
                else:
                    self.assertEqual(argv, ["init", "--host-mode", "--no-scheduler"])
                    worker_ctx = Ctx(cfg=config.load(), host_id=hid)
                    worker_ctx.set("caller", Caller(host=hid))
                    data = init.init(worker_ctx, framework="none", scheduler=False, host_mode=True)
                return Envelope(" ".join(argv), hid, data=data)
        def bootstrap(cfg, hid, command, payload=b""):
            return b"" if payload else json.dumps(sys.executable).encode()
        with mock.patch.object(hosts.socket, "gethostname", return_value="Work-Desk.example"), \
             mock.patch.object(util, "_runner", return_value=util.Proc(1, "", "no server")), \
             mock.patch.object(hosts, "_archive", return_value=b"archive"), \
             mock.patch.object(hosts, "_bootstrap", side_effect=bootstrap), \
             mock.patch.object(transport, "call", side_effect=remote), \
             mock.patch.object(transport, "local_dispatch", return_value=None), \
             mock.patch("airship.framework.loader.extract_builtins", return_value=[]), \
             mock.patch("airship.framework.loader.sync", return_value={}):
            result = hosts.cmd_host_deploy(ctx, Namespace(id="all"))
        self.assertEqual(set(result["hosts"]), {"work-desk", "box-a", "box-b"})
        self.assertTrue(all(row["ok"] for row in result["hosts"].values()))
        self.assertEqual(config.load().self_id, "work-desk")
        self.assertEqual(store.read_json(paths.host_file())["self"], "work-desk")
        self.assertEqual(store.read_json(paths.unit_state("running")), {"name": "running", "host": "work-desk", "pane_pid": 42, "updated": mock.ANY})
        self.assertEqual(store.read_json(paths.history_dir() / "closed.json")["host"], "work-desk")
        self.assertEqual(store.read_json(paths.decisions_dir() / "question.json")["asker"]["host"], "work-desk")
        self.assertEqual(store.read_json(paths.decisions_dir() / "question.json")["host"], "work-desk")
        for hid, root in workers.items():
            doc = store.read_json(root / "home/host.json")
            self.assertEqual(doc["self"], hid)
            self.assertEqual(doc["controller"], "work-desk")
            self.assertEqual(set(doc["inventory"]), {"work-desk", "box-a", "box-b"} - {hid})
            self.assertEqual(doc["host"]["permissions"]["mode"], "ask")
            self.assertFalse((root / "home/config.json").exists())

    def test_worker_all_skips_only_a_controller_without_an_ssh_route(self):
        self.cfg.raw["hosts"]["box-b"] = {"ssh": "route-b"}
        config._apply(inventory.host_doc(self.cfg, "box-a"))
        cfg = config.load()
        ctx = Ctx(cfg=cfg, host_id="box-a")
        ctx.set("caller", Caller(host="box-a"))
        self.assertEqual(set(inventory._routable_ids(cfg)), {"box-a", "box-b"})
        seen = []
        def snapshot(ctx, ids, brief=False):
            seen.extend(ids)
            return {"hosts": [{"id": hid, "reachable": True, "units": []} for hid in ids]}
        with mock.patch.object(status, "_status", side_effect=snapshot):
            status.cmd_status(ctx, Namespace(host="all", watch=False, brief=False))
            status.cmd_ls(ctx, Namespace(host="all", role=None, parent=None, dead=False, other=False))
        self.assertEqual(seen, ["box-b", "box-a"] * 2)
        def call(cfg, hid, argv, **kwargs):
            self.assertNotEqual(hid, "desk")
            return Envelope("doctor", hid, data={"checks": []})
        with mock.patch.object(transport, "call", side_effect=call) as calls:
            doctor.cmd_doctor(ctx, Namespace(host="all", mesh=False, canary=False, repair=False, live=False, strict=False))
        self.assertEqual(calls.call_count, 2)
        cfg.raw["hosts"]["desk"]["ssh"] = "desk-route"
        self.assertIn("desk", inventory._routable_ids(cfg))
        cfg.raw["hosts"]["box-b"].pop("ssh")
        self.assertIn("box-b", inventory._routable_ids(cfg), "missing worker routes must still fail")
        with mock.patch.object(status, "_status", return_value={"hosts": [{"id": "desk", "reachable": False}]}):
            with self.assertRaises(errors.AirshipError) as caught:
                status.cmd_status(ctx, Namespace(host="all", watch=False, brief=False))
        self.assertEqual(caught.exception.kind, "partial")

    def test_reserved_host_name_and_legacy_worker_hint(self):
        with self.assertRaises(errors.AirshipError) as caught:
            hosts.add(self.ctx, "local", "route", {}, deploy=False)
        self.assertEqual(caught.exception.code, "invalid_name")
        legacy = config.Config(raw={"self": "local", "hosts": {"local": {}, "box": {"ssh": "route"}}})
        config._apply(inventory.host_doc(legacy, "box"))
        with self.assertRaises(errors.AirshipError) as caught:
            config._controller(config.load())
        self.assertIn("controller machine holding config.json", caught.exception.hint)
        self.assertNotEqual(caught.exception.hint, "run this command on local")

    def test_active_move_blocks_legacy_rename_before_config_changes(self):
        cfg = config.Config(raw={"self": "local", "hosts": {"local": {}}})
        config.save(cfg)
        ctx = Ctx(cfg=cfg, host_id="local")
        before = paths.config_file().read_bytes()
        store.write_json(paths.moves_dir() / "operation.src.json", {"id": "operation", "state": "frozen"})
        with self.assertRaises(errors.AirshipError) as caught:
            hosts._ensure_controller_name(ctx)
        self.assertEqual(caught.exception.code, "move_in_progress")
        self.assertEqual(paths.config_file().read_bytes(), before)
