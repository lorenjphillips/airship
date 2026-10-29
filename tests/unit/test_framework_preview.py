"""Rendered previews use launch inputs without runtime or framework side effects."""
from pathlib import Path
from unittest import mock

from airship import paths, store, util
from airship.cli import catalog, main, text
from airship.core import units
from airship.framework import loader, roles
from airship.model import Envelope, HostConfig
from tests.unit.test_units import UnitFixture


class TestFrameworkPreview(UnitFixture):
    def setUp(self):
        super().setUp()
        root = Path(self.tmp) / "policy"
        store.write_json(root / "framework.json", {
            "api": 1, "name": "example", "version": "1.0.0", "summary": "Example",
            "requires_core": ">=1.0,<2", "settings": {
                "message": {"type": "string", "default": "Check the result"}},
            "roles": {"check": {"kind": "lane", "runtime": "codex", "ref": {"type": "none"},
                                  "cwd": {"strategy": "caller"}}},
            "brief": {"sections": [{"id": "rules", "file": "rules.md", "for": ["lane"],
                                      "when": "permission.ask"}]}})
        store.write_text(root / "rules.md", "{{settings.message}} on {{host.label}} as {{unit.name}}.")
        self.cfg.raw["framework"] = str(root)
        self.ctx.set("fw", loader.load(self.cfg))
        self.stack.enter_context(mock.patch("pathlib.Path.cwd", return_value=Path(self.cwd)))

    def dispatch(self, *argv):
        return main.dispatch(["framework", "show", *argv], {
            "cfg": self.cfg, "host_id": "local", "host": self.host, "caller": self.ctx.caller})

    def snapshot(self):
        return {str(p.relative_to(self.tmp)): p.read_bytes()
                for p in Path(self.tmp).rglob("*") if p.is_file()}

    def test_local_preview_is_read_only_and_matches_launch_delivery(self):
        before = self.snapshot()
        with mock.patch("airship.framework.exec.call", side_effect=AssertionError("hook ran")), \
             mock.patch("airship.core.units.start", side_effect=AssertionError("launch ran")):
            result = self.dispatch("--render", "check")
        self.assertTrue(result.ok, result.error)
        self.assertEqual(before, self.snapshot())
        self.assertIn("Check the result", result.data["brief"])
        self.assertEqual(text.render("framework show", result.data), result.data["brief"])
        schema = catalog.load_schema("framework")
        self.assertEqual(util.schema_errors(schema["$defs"]["data_framework_show"],
                                            result.data, root=schema), [])
        spec = roles.compile_role(self.ctx, "check", None, {"name": "preview", "host": "local"})
        units.start(self.ctx, spec)
        self.assertEqual(result.data["brief"], (paths.unit_dir("preview") / "brief.md").read_text())
        self.assertEqual(result.data["brief"], self.rt.launched[-1].brief)

    def test_role_rendering_uses_launch_inventory_instead_of_sample_host(self):
        root = Path(self.tmp) / "policy"
        store.write_text(root / "rules.md", "{{#each hosts}}{{this.id}}:{{this.slots}}{{/each}}")
        self.ctx.set("fw", loader.load(self.cfg))
        result = self.dispatch("--render", "check")
        self.assertTrue(result.ok, result.error)
        self.assertIn(f"local:{self.host.slots}", result.data["brief"])
        self.assertNotIn("host-a", result.data["brief"])
        spec = roles.compile_role(self.ctx, "check", None, {"name": "inventory", "host": "local"})
        units.start(self.ctx, spec)
        self.assertIn(f"local:{self.host.slots}", self.rt.launched[-1].brief)
        self.assertNotIn("host-a", self.rt.launched[-1].brief)

    def test_explicit_local_host_and_unknown_role(self):
        result = self.dispatch("--render", "check", "--host", "local")
        self.assertTrue(result.ok, result.error)
        self.assertEqual(result.data["host"], "local")
        result = self.dispatch("--render", "missing")
        self.assertEqual((result.exit_code, result.error["code"]), (4, "role_not_found"))

    def test_target_host_inventory_and_permissions_are_rendered(self):
        host = HostConfig(id="host-b", label="Build box", permissions={"mode": "unattended"})
        self.cfg.raw["hosts"]["host-b"] = {"label": "Build box", "permissions": {"mode": "unattended"}}
        with mock.patch("airship.inventory.is_local", return_value=True), \
             mock.patch("airship.inventory.hosts", return_value=[self.host, host]):
            result = main.dispatch(["framework", "show", "--render", "check", "--host", "host-b"],
                                   {"cfg": self.cfg, "host_id": "host-b", "host": host,
                                    "caller": self.ctx.caller})
        self.assertTrue(result.ok, result.error)
        self.assertEqual(result.data["host"], "host-b")
        self.assertIn("on host host-b", result.data["brief"])
        self.assertNotIn("Check the result", result.data["brief"])

    def test_remote_host_uses_existing_forwarding(self):
        answer = Envelope(command="framework show", host="host-b", data={"brief": "Remote brief"})
        with mock.patch("airship.inventory.is_local", return_value=False), \
             mock.patch("airship.transport.call", return_value=answer) as call:
            result = self.dispatch("--render", "check", "--host", "host-b")
        self.assertEqual(result.host, "host-b")
        self.assertEqual(call.call_args.args[1:], ("host-b", ["framework", "show", "--render", "check"]))

    def test_first_use_default_skips_hooks_and_installs_no_state(self):
        self.cfg.raw["framework"] = "default"
        before = self.snapshot()
        with mock.patch("airship.framework.exec.call", side_effect=AssertionError("hook ran")), \
             mock.patch("airship.framework.loader.extract_builtins", side_effect=AssertionError("install ran")):
            for role in ("build", "review", "resolve", "gate", "orchestrator"):
                with self.subTest(role=role):
                    result = self.dispatch("--render", role)
                    self.assertTrue(result.ok, result.error)
        self.assertEqual(before, self.snapshot())
        self.assertFalse((paths.builtin_frameworks_dir() / "default").exists())
        self.assertEqual(result.data["inputs"]["resolver"], "skipped")

    def test_render_conflicts_and_named_framework(self):
        for flag in ("--resolved", "--block"):
            args = [flag] if flag == "--resolved" else [flag, "brief"]
            result = self.dispatch("--render", "check", *args)
            self.assertEqual(result.error["code"], "bad_args")
        result = self.dispatch(self.cfg.raw["framework"], "--render", "check")
        self.assertTrue(result.ok, result.error)
