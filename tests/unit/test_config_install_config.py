"""Config and inventory tests using isolated homes and scripted transports."""
import copy
import io
import json
import os
from pathlib import Path
import tempfile
import unittest
from argparse import Namespace
from unittest import mock

from airship import VERSION, config, errors, inventory, paths, store
from airship.context import Ctx
from airship.model import Caller, Envelope
from tests.fakes.transport import FakeTransport


class HomeTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="airship-config-")
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.env = mock.patch.dict(os.environ, {"AIRSHIP_HOME": str(self.root / "airship"), "HOME": str(self.root), "AIRSHIP_TEST": "1"})
        self.env.start()
        self.addCleanup(self.env.stop)
        for name in ("AIRSHIP_FRAMEWORK", "AIRSHIP_TMUX_SOCKET", "AIRSHIP_MOVE_VERIFY_S"):
            os.environ.pop(name, None)
        self.cfg = config.Config(raw={"self": "desk", "hosts": {"desk": {}, "box-a": {"ssh": "worker"}}, "tmux": {"socket": "airship-test-config-unit", "watch": []}}, implicit=False)
        self.ctx = Ctx(cfg=self.cfg, host_id="desk")
        self.ctx.set("caller", Caller(host="desk"))

    def write_config(self):
        config.save(self.cfg)


class TestConfig(HomeTest):
    def test_managed_caller_cannot_push_a_looser_host_document(self):
        from airship.cli import main
        config._apply(inventory.host_doc(self.cfg, 'desk'))
        for field, value in (('permissions', {'mode': 'unattended'}), ('permission_mode', 'unattended')):
            with self.subTest(field=field):
                doc = inventory.host_doc(self.cfg, 'desk')
                doc['host'][field] = value
                doc['digest'] = config._digest(doc)
                result = main.dispatch(['_host', 'apply'], {'cfg': config.load(), 'host_id': 'desk',
                    'caller': Caller(kind='unit', unit='worker', host='desk'),
                    'stdin': io.BytesIO(json.dumps(doc).encode())})
                self.assertFalse(result.ok)
                self.assertEqual(result.error['code'], 'operator_only')
                self.assertEqual(store.read_json(paths.host_file())['host']['permissions']['mode'], 'ask')

    def test_managed_caller_can_push_settings_without_changing_permissions(self):
        from airship.cli import main
        config._apply(inventory.host_doc(self.cfg, 'desk'))
        self.cfg.raw['history'] = {'keep': 30}
        doc = inventory.host_doc(self.cfg, 'desk')
        result = main.dispatch(['_host', 'apply'], {'cfg': config.load(), 'host_id': 'desk',
            'caller': Caller(kind='unit', unit='worker', host='desk'),
            'stdin': io.BytesIO(json.dumps(doc).encode())})
        self.assertTrue(result.ok, result.error)
        self.assertEqual(store.read_json(paths.host_file())['settings']['history']['keep'], 30)

    def test_implicit_defaults_and_no_ssh(self):
        cfg = config.load()
        self.assertTrue(cfg.implicit)
        self.assertEqual(inventory.self_id(cfg), "local")
        self.assertEqual(len(inventory.hosts(cfg)), 1)
        self.assertEqual(config.get(cfg, "decisions.max_open"), 5)
        self.assertEqual(inventory.get(cfg, "local").mode, "ask")

    def test_load_errors_have_location_and_version(self):
        paths.ensure_layout()
        paths.config_file().write_text('{\n"self": }')
        with self.assertRaises(errors.AirshipError) as caught:
            config.load()
        self.assertEqual(caught.exception.code, "config_invalid")
        self.assertEqual(caught.exception.details["line"], 2)
        paths.config_file().write_text('{"version": 999}')
        with self.assertRaises(errors.AirshipError) as caught:
            config.load()
        self.assertEqual(caught.exception.code, "config_version")

    def test_get_raw_and_validate_survive_invalid_config(self):
        paths.ensure_layout()
        paths.config_file().write_text('{invalid')
        result = config.cmd_config_validate(self.ctx, Namespace())
        self.assertFalse(result["valid"])
        config.cmd_config_get(self.ctx, Namespace(raw=True))
        self.assertEqual(self.ctx.raw_output, '{invalid')

    def test_load_unknown_keys_and_get_warning(self):
        self.cfg.raw["future_setting"] = True
        self.write_config()
        loaded = config.load()
        self.assertTrue(loaded.raw["future_setting"])
        config.cmd_config_get(self.ctx, Namespace(key=None, raw=False, resolved=False))
        self.assertEqual(self.ctx.warnings[0]["code"], "unknown_config_key")

    def test_set_unset_and_failed_edits_are_atomic(self):
        config.set_(self.cfg, "decisions.max_open", 9)
        self.assertEqual(config.get(self.cfg, "decisions.max_open"), 9)
        before = copy.deepcopy(self.cfg.raw)
        for key, value in (("decisions.max_open", "nine"), ("decisions.nope", 1), ("context.codex.limit_pct", 120), ("defaults.agent_runtime", "other")):
            with self.subTest(key=key), self.assertRaises(errors.AirshipError):
                config.set_(self.cfg, key, value)
            self.assertEqual(before, self.cfg.raw)
        config.unset(self.cfg, "decisions.max_open")
        self.assertEqual(config.get(self.cfg, "decisions.max_open"), 5)

    def test_protected_keys_and_ancestor_replacements(self):
        self.cfg.raw["hosts"]["box-a"]["permissions"] = {"mode": "unattended"}
        for key, value in (("hosts.box-a.permissions.mode", "ask"), ("hosts.box-a.permissions", {}), ("hosts.box-a", {"ssh": "worker"}), ("hosts", {})):
            with self.subTest(key=key), self.assertRaises(errors.AirshipError) as caught:
                config.set_(self.cfg, key, value)
            self.assertEqual(caught.exception.code, "protected_key")
            with self.assertRaises(errors.AirshipError) as caught:
                config.unset(self.cfg, key)
            self.assertEqual(caught.exception.code, "protected_key")

    def test_known_dynamic_keys(self):
        for key, value in (("models.codex.lane.model", "example-choice"), ("models.claude.windows.example-choice", 200000), ("tiers.custom.codex.effort", "high"), ("framework_settings.custom.option", 1)):
            config.set_(self.cfg, key, value)
            self.assertEqual(config.get(self.cfg, key), value)
        for key in ("models.codex.mystery.model", "context.codex.mystery", "models.other.lane.model", "hosts.box-a.models.codex.lane.mystery"):
            with self.assertRaises(errors.AirshipError) as caught:
                config.set_(self.cfg, key, 1)
            self.assertEqual(caught.exception.code, "unknown_key")

    def test_schema_types_and_host_constraints(self):
        invalid = [{"hosts": {"BAD": {}}}, {"hosts": {"auto": {}}}, {"hosts": {"box": {"ssh": "-oProxyCommand=x"}}},
                   {"hosts": {"box": {"slots": True}}}, {"hosts": {"box": {"min_free_pct": 91}}},
                   {"hosts": {"box": {"accepts": ["other"]}}}, {"notify": {"command": "shell"}},
                   {"context": {"codex": {"limit": -1}}}, {"models": {"codex": {"lane": {"model": 1}}}},
                   {"hosts": {"box": {"repos": {"url": 8}}}}, {"tick": {"fast_seconds": 0}}]
        for raw in invalid:
            with self.subTest(raw=raw):
                self.assertTrue(config.validate(raw))
        self.assertEqual(config.validate({"hosts": {"box": {"min_disk_gb": 2.5}}}), [])

    def test_save_minimal_and_permissions(self):
        self.cfg.raw["tick"] = copy.deepcopy(config.DEFAULTS["tick"])
        self.write_config()
        self.assertNotIn("tick", json.loads(paths.config_file().read_text()))
        self.assertEqual(paths.config_file().stat().st_mode & 0o777, 0o600)

    def test_host_overlays_and_fixed_env_overrides(self):
        self.cfg.raw["models"] = {"codex": {"lane": {"model": "example-choice", "effort": "high"}}}
        self.cfg.raw["hosts"]["box-a"]["models"] = {"codex": {"lane": {"effort": "low"}}}
        with mock.patch.dict(os.environ, {"AIRSHIP_FRAMEWORK": "none", "AIRSHIP_TMUX_SOCKET": "probe", "AIRSHIP_MOVE_VERIFY_S": "8", "AIRSHIP_PERMISSIONS": "unattended"}):
            result = config.resolved(self.cfg, "box-a")
        self.assertEqual(result["models"]["codex"]["lane"], {"model": "example-choice", "effort": "low"})
        self.assertEqual(result["framework"], "none")
        self.assertEqual(result["moves"]["verify_s"], 8)
        self.assertNotIn("permissions", result)
        self.assertNotIn("effort", self.cfg.raw["hosts"]["desk"])

    def test_worker_uses_pushed_settings_and_refuses_writes(self):
        doc = inventory.host_doc(self.cfg, "box-a")
        config._apply(doc)
        cfg = config.load()
        self.assertEqual(cfg.self_id, "box-a")
        self.assertEqual([h.id for h in inventory.hosts(cfg)], ["desk", "box-a"])
        with self.assertRaises(errors.AirshipError) as caught:
            config.set_(cfg, "history.keep", 3)
        self.assertEqual(caught.exception.code, "not_controller")
        self.assertIn("desk", caught.exception.hint)

    def test_push_partial_retains_change_and_marks_stale(self):
        self.write_config()
        fake = FakeTransport()
        fake.down.add("box-a")
        with fake.installed(), self.assertRaises(errors.AirshipError) as caught:
            config.cmd_config_set(self.ctx, Namespace(key="history.keep", value="7", host=None))
        self.assertEqual(caught.exception.code, "stale_hosts")
        self.assertEqual(config.load().raw["history"]["keep"], 7)
        self.assertTrue(store.read_json(paths.state_dir() / "hosts.json")["box-a"]["stale"])
        self.assertEqual(caught.exception.data["pushed"], ["desk"])
        with fake.installed():
            fake.down.clear()
            self.assertEqual(config.cmd_config_push(self.ctx, Namespace(host="box-a"))["pushed"], ["box-a"])

    def test_host_apply_idempotent_and_detects_mismatch(self):
        doc = inventory.host_doc(self.cfg, "desk")
        self.ctx.stdin = io.BytesIO(json.dumps(doc).encode())
        result = config.cmd__host_apply(self.ctx, Namespace())
        self.assertTrue(result["applied"])
        self.assertEqual(config._apply(doc)["previous_digest"], doc["digest"])
        changed = copy.deepcopy(doc)
        changed["host"]["slots"] = 99
        with self.assertRaises(errors.AirshipError):
            config._apply(changed)
        changed = inventory.host_doc(self.cfg, "box-a")
        with self.assertRaises(errors.AirshipError):
            config._apply(changed)
        changed = copy.deepcopy(doc)
        changed["airship_version"] = "999.0.0"
        with self.assertRaises(errors.AirshipError) as caught:
            config._apply(changed)
        self.assertEqual(caught.exception.code, "version_skew")

    def test_apply_records_permission_audit_and_event(self):
        doc = inventory.host_doc(self.cfg, "desk")
        config._apply(doc)
        self.cfg.raw["hosts"]["desk"]["permissions"] = {"mode": "auto"}
        changed = inventory.host_doc(self.cfg, "desk")
        config._apply(changed)
        config._apply(changed)
        self.assertEqual(len(store.read_jsonl(paths.audit_file())), 1)
        self.assertEqual(store.read_jsonl(paths.events_file())[0]["seq"], 1)

    def test_host_document_preserves_running_work_unless_apply_is_explicit(self):
        self.cfg.raw["hosts"]["desk"]["permissions"] = {"mode": "unattended"}
        old = inventory.host_doc(self.cfg, "desk")
        self.cfg.raw["hosts"]["desk"]["permissions"] = {"mode": "ask"}
        doc = inventory.host_doc(self.cfg, "desk")
        for apply in (None, "idle", "now"):
            with self.subTest(apply=apply):
                config._apply(old)
                changed = copy.deepcopy(doc)
                if apply:
                    changed["permissions_apply"] = apply
                    changed["digest"] = config._digest(changed)
                result = config._apply(changed)
                self.assertEqual(result["permission_change"]["apply"], apply or "next-restart")


class TestInventory(HomeTest):
    def test_defaults_order_aliases_and_ambiguity(self):
        self.assertEqual([h.id for h in inventory.hosts(self.cfg)], ["desk", "box-a"])
        self.assertEqual(inventory.get(self.cfg, "worker").slots, 2)
        self.cfg.raw["hosts"]["desk"]["label"] = "Shared"
        self.cfg.raw["hosts"]["box-a"]["label"] = "Shared"
        with self.assertRaises(errors.AirshipError) as caught:
            inventory.get(self.cfg, "Shared")
        self.assertEqual(caught.exception.exit_code, 9)
        self.assertEqual(inventory.get(self.cfg, "desk").id, "desk")

    def test_targets_preserve_pane_syntax(self):
        for text, expected in (("box-a:unit", ("box-a", "unit")), ("box-a:default:%3", ("box-a", "default:%3")),
                               ("box-a:%3", ("box-a", "%3")), ("default:%3", (None, "default:%3")), ("unit", (None, "unit"))):
            self.assertEqual(inventory.parse_target(text, self.cfg), expected)

    def test_canonical_document_digest_is_stable(self):
        doc = inventory.host_doc(self.cfg, "box-a")
        self.assertNotIn("box-a", doc["inventory"])
        self.assertEqual(doc["host"]["permissions"], {"mode": "ask"})
        second = copy.deepcopy(doc)
        second["pushed_at"] += 1
        self.assertEqual(config._digest(doc), config._digest(second))
        second["settings"]["history"]["keep"] = 9
        self.assertNotEqual(config._digest(doc), config._digest(second))


class TestDottedMaps(HomeTest):
    def test_dotted_framework_setting_is_one_key(self):
        config.set_(self.cfg, "framework_settings.custom.option", 5)
        self.assertEqual(self.cfg.raw["framework_settings"], {"custom.option": 5})
        self.assertEqual(config.get(self.cfg, "framework_settings.custom.option"), 5)
        config.unset(self.cfg, "framework_settings.custom.option")
        self.assertEqual(self.cfg.raw["framework_settings"], {})

    def test_dotted_model_window_and_repo_maps(self):
        config.set_(self.cfg, "models.claude.windows.example.version", 200000)
        self.assertEqual(self.cfg.raw["models"]["claude"]["windows"], {"example.version": 200000})
        self.assertEqual(config.get(self.cfg, "models.claude.windows.example.version"), 200000)
        config.set_(self.cfg, "hosts.box-a.repos.https://example.invalid/app.git", "~/src/app")
        self.assertEqual(self.cfg.raw["hosts"]["box-a"]["repos"], {"https://example.invalid/app.git": "~/src/app"})


class TestPushEffects(HomeTest):
    def test_scheduler_failure_keeps_old_document_for_retry(self):
        old = inventory.host_doc(self.cfg, "desk")
        config._apply(old)
        self.cfg.raw["tick"] = {"fast_seconds": 120}
        changed = inventory.host_doc(self.cfg, "desk")
        with mock.patch("airship.host.scheduler.status", return_value={"installed": True}), mock.patch("airship.host.scheduler.install", side_effect=errors.internal("service failed")):
            with self.assertRaises(errors.AirshipError):
                config._apply(changed)
        self.assertEqual(store.read_json(paths.host_file())["digest"], old["digest"])
        with mock.patch("airship.host.scheduler.status", return_value={"installed": True}), mock.patch("airship.host.scheduler.install", return_value=[]) as install:
            config._apply(changed)
        self.assertIn(120, install.call_args.args[0])

    def test_unknown_model_warns_and_is_saved_unchanged(self):
        self.write_config()
        fake = FakeTransport({"desk": Envelope("models ls", "desk", data={"hosts": [{"runtimes": {"codex": {"models": []}}}]}),
                              "box-a": Envelope("models ls", "box-a", data={"hosts": [{"runtimes": {"codex": {"models": []}}}]})})
        with fake.installed():
            config.cmd_config_set(self.ctx, Namespace(key="models.codex.lane.model", value="example-choice", host=None))
        self.assertEqual(config.get(config.load(), "models.codex.lane.model"), "example-choice")
        self.assertEqual({w["code"] for w in self.ctx.warnings}, {"model_unverified"})
