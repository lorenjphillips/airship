"""CLI, framework and install regressions in disposable homes with fake transports."""
import tests  # Install process and filesystem guards before application imports.
import copy
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from argparse import Namespace
from pathlib import Path
from unittest import mock

from airship import config, errors, inventory, paths, store, transport, util
from airship.cli import catalog, guide, main, text
from airship.context import Ctx
from airship.framework import exec as hooks, loader, roles
from airship.install import hosts, skill, tour, uninstall
from airship.model import Caller, Envelope, Unit

ROOT = Path(__file__).resolve().parents[2]


class Isolated(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="airship-cli-review-")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        # Framework behavior uses fixture config, never the checkout's git overlay.
        self.enterContext(mock.patch.dict(main.LOADERS, {"fw": lambda ctx: loader.load(ctx.cfg)}))
        patch = mock.patch.dict(os.environ, {"HOME": str(self.root), "AIRSHIP_HOME": str(self.root / "state"), "AIRSHIP_TEST": "1"})
        patch.start()
        self.addCleanup(patch.stop)
        for key in ("AIRSHIP_FRAMEWORK", "AIRSHIP_FORWARDED", "AIRSHIP_CALLER", "AIRSHIP_JSON", "AIRSHIP_UNIT"):
            os.environ.pop(key, None)
        self.cfg = config.Config(raw={"self": "local", "framework": "none", "hosts": {"local": {}, "box-a": {"ssh": "box-a"}, "box-b": {"ssh": "box-b"}}})
        self.ctx = Ctx(cfg=self.cfg, host_id="local")
        self.ctx.set("caller", Caller(host="local"))
        self.ctx.set("host", inventory.get(self.cfg, "local"))
        self.overrides = {"cfg": self.cfg, "host_id": "local", "host": self.ctx.host, "caller": self.ctx.caller}

    def dispatch(self, *argv, **overrides):
        return main.dispatch(list(argv), {**self.overrides, **overrides})

    def child(self, directory="mine", **entries):
        p = paths.frameworks_dir() / directory
        p.mkdir(parents=True)
        store.write_json(p / "framework.json", {"api": 1, "name": directory, "version": "0.1.0", "summary": "Fixture policy", "requires_core": ">=1.0,<2", "extends": "default", **entries})
        return p


class TestCLIHardening(Isolated):
    def test_remote_unit_and_pane_targets_are_host_local_at_dispatch(self):
        for argv in (("show", "box-a:worker"), ("peek", "box-a:default:%7"), ("adopt", "box-a:default:%7")):
            with self.subTest(argv=argv), mock.patch.object(transport, "call", return_value=Envelope(argv[0], "box-a", data={})) as call:
                result = self.dispatch(*argv)
                self.assertTrue(result.ok, result.error)
                self.assertEqual(call.call_args.args[1], "box-a")
                self.assertEqual(call.call_args.args[2][1], argv[1].removeprefix("box-a:"))

    def test_local_qualified_target_is_unqualified(self):
        with mock.patch.object(main, "resolve_handler", return_value=lambda ctx, a: {"target": a.target}):
            self.assertEqual(self.dispatch("show", "local:worker").data, {"target": "worker"})

    def test_conflicting_host_and_target_are_usage(self):
        result = self.dispatch("show", "box-a:worker", "--host", "box-b")
        self.assertEqual(result.exit_code, 2)

    def test_unique_remote_match_and_ambiguity(self):
        def responses(*args, **kwargs):
            return {"box-a": Envelope("ls", "box-a", data={"units": [{"name": "worker"}]}),
                    "box-b": Envelope("ls", "box-b", data={"units": []})}
        with mock.patch("airship.core.units.list_units", return_value=[]), mock.patch.object(transport, "fanout", side_effect=responses), mock.patch.object(transport, "call", return_value=Envelope("show", "box-a", data={})) as call:
            self.assertTrue(self.dispatch("show", "worker").ok)
            self.assertEqual(call.call_args.args[1], "box-a")
        both = responses()
        both["box-b"].data["units"] = [{"name": "worker"}]
        with mock.patch("airship.core.units.list_units", return_value=[]), mock.patch.object(transport, "fanout", return_value=both):
            result = self.dispatch("show", "worker")
        self.assertEqual(result.exit_code, 9)
        self.assertEqual(result.error["details"]["matches"], ["box-a:worker", "box-b:worker"])

    def test_decision_ids_resolve_across_hosts_without_marking_delivery(self):
        id_ = "d-123456abcdef"
        responses = {"box-a": Envelope("decisions ls", "box-a", data={"decisions": [{"id": id_}]}),
                     "box-b": Envelope("decisions ls", "box-b", data={"decisions": []})}
        with mock.patch.object(transport, "fanout", return_value=responses), mock.patch.object(transport, "call", return_value=Envelope("decisions get", "box-a", data={})) as call:
            self.assertTrue(self.dispatch("decisions", "get", id_).ok)
            self.assertEqual(call.call_args.args[1], "box-a")
            self.assertTrue(self.dispatch("decisions", "resolve", id_, "--operator").ok)
            self.assertEqual(call.call_args.args[1], "box-a")
            self.assertIn("resolve", call.call_args.args[2])

    def test_fanout_catalog_commands_keep_partial_rows(self):
        for command, field in ((["models", "ls"], "hosts"), (["history", "ls"], "records"), (["decisions", "ls"], "decisions"), (["move", "ls"], "moves"), (["reap"], "reaped")):
            rows = {"local": Envelope(" ".join(command), "local", data={field: [{"id": "fixture"}]}),
                    "box-a": Envelope(" ".join(command), "box-a", ok=False, error=errors.unreachable("fixture offline").to_json())}
            with self.subTest(command=command), mock.patch.object(transport, "fanout", return_value=rows) as fanout:
                result = self.dispatch(*command, "--host", "all")
                self.assertEqual(result.exit_code, 8)
                self.assertEqual(result.data[field], [{"id": "fixture"}])
                self.assertIn("box-a", result.error["details"]["hosts"])
                self.assertNotIn("--host", fanout.call_args.args[2])

    def test_local_unit_wins_without_remote_probe(self):
        with mock.patch("airship.core.units.list_units", return_value=[Unit("worker", "local")]), mock.patch.object(transport, "fanout", side_effect=AssertionError("local wins")), mock.patch.object(main, "resolve_handler", return_value=lambda c, a: {}):
            self.assertTrue(self.dispatch("show", "worker").ok)

    def test_send_stdin_and_local_file_are_forwarded_verbatim(self):
        message = "Keep  two spaces.\nSecond line.\n"
        p = self.root / "message.txt"
        p.write_text(message)
        for flags, source in ((("--stdin",), io.BytesIO(message.encode())), (("--file", "-"), io.BytesIO(message.encode())), (("--file", str(p)), None)):
            with self.subTest(flags=flags), mock.patch.object(transport, "call", return_value=Envelope("send", "box-a", data={})) as call:
                result = self.dispatch("send", "box-a:worker", *flags, stdin=source)
            self.assertTrue(result.ok, result.error)
            argv = call.call_args.args[2]
            self.assertEqual(argv[argv.index("--text") + 1], message)

    def test_send_file_and_encoding_errors_are_usage(self):
        p = self.root / "bytes.txt"
        p.write_bytes(b"\xff")
        for flags in (("--file", str(p)), ("--file", str(self.root / "absent"))):
            with self.subTest(flags=flags):
                result = self.dispatch("send", "local:worker", *flags)
                self.assertEqual((result.exit_code, result.error["code"]), (2, "invalid_value"))

    def test_remote_events_are_wrapped_once_and_streaming_is_conditional(self):
        def stream(cfg, host, argv, **kwargs):
            kwargs["on_event"]({"schema": "airship/v1", "command": "wait", "host": host, "event": {"type": "waiting", "ts": 1}})
            return Envelope("wait", host, data={"met": True})
        events = []
        with mock.patch.object(transport, "stream", side_effect=stream):
            self.assertTrue(self.dispatch("wait", "box-a:worker", "--until", "idle", emit=events.append).ok)
        self.assertEqual(events, [{"type": "waiting", "ts": 1}])
        with mock.patch.object(transport, "stream", side_effect=AssertionError("not watching")), mock.patch.object(transport, "call", return_value=Envelope("status", "box-a", data={})):
            self.assertTrue(self.dispatch("status", "--host", "box-a").ok)

    def test_globals_do_not_consume_plain_command_arguments(self):
        argv = ["lane", "run", "task", "--host", "box-a", "--", "tool", "--host", "other", "--json"]
        self.assertEqual(main._strip_host(argv), ["lane", "run", "task", "--", "tool", "--host", "other", "--json"])
        self.assertFalse(main._json_requested(["lane", "run", "task", "--", "tool", "--json"]))

    def test_raw_attach_routes_with_tty_and_respects_no_tty(self):
        spec, ns = main.parse(["attach", "box-a:worker"])
        ctx = main.make_ctx(spec, ns, json_mode=True, overrides=self.overrides)
        with mock.patch.object(main.sys.stdin, "isatty", return_value=True), mock.patch.object(transport, "ssh_argv", return_value=["ssh", "-t", "fixture"]) as ssh:
            env, result = main._run(spec, ns, ctx)
        self.assertTrue(env.ok, env.error)
        self.assertEqual(result["exec"]["argv"], ["ssh", "-t", "fixture"])
        self.assertTrue(ssh.call_args.kwargs["tty"])
        spec, ns = main.parse(["attach", "box-a:worker"])
        with mock.patch.object(main.sys.stdin, "isatty", return_value=False):
            env, _ = main._run(spec, ns, main.make_ctx(spec, ns, json_mode=True, overrides=self.overrides))
        self.assertEqual(env.exit_code, 2)

    def attach_result(self, *args):
        spec, ns = main.parse(["attach", *args])
        ctx = main.make_ctx(spec, ns, json_mode=True, overrides=self.overrides)
        return main._run(spec, ns, ctx)[0]

    def test_plain_shell_plan_and_exec_are_isolated_from_agent(self):
        from airship.core import units
        cwd = self.root / "project with 'quotes' $(literal)"
        cwd.mkdir()
        spec, ns = main.parse(["attach", "worker", "--shell", "--dry-run"])
        unit = Unit(name="worker", host="local", dir=str(cwd))
        with mock.patch.object(units, "find", return_value=unit), mock.patch.object(units.platform, "login_shell", return_value="/bin/zsh"), mock.patch.object(units.tmux, "Server") as server:
            result = self.attach_result("worker", "--shell", "--dry-run")
            self.assertTrue(result.ok, result.error)
            self.assertEqual(result.data["argv"], ["/bin/zsh", "-l"])
            self.assertEqual(result.data["cwd"], str(cwd))
            self.assertTrue(all(value is None for value in result.data["env"].values()))
            ns.dry_run = False
            self.ctx.dry_run = False
            with mock.patch.object(units.sys.stdin, "isatty", return_value=True), mock.patch.object(units.os, "chdir") as chdir, mock.patch.object(units.os, "execvpe") as execute, mock.patch.dict(os.environ, {"AIRSHIP_UNIT": "worker", "AIRSHIP_CALLER": "fixture", "AIRSHIP_FORWARDED": "1", "TMUX": "fixture", "TMUX_PANE": "%1"}):
                units.cmd_attach(self.ctx, ns)
                chdir.assert_called_once_with(str(cwd))
                self.assertEqual(execute.call_args.args[:2], ("/bin/zsh", ["/bin/zsh", "-l"]))
                for key in result.data["env"]:
                    self.assertNotIn(key, execute.call_args.args[2])
            server.return_value.attach_argv.assert_not_called()

    def test_plain_shell_refuses_panes_nesting_missing_directory_and_no_tty(self):
        from airship.core import units
        with mock.patch.object(units, "find", return_value=Unit(name="worker", host="local", dir=str(self.root))):
            for args in (["default:%1", "--shell"], ["worker", "--shell", "--nest"]):
                result = self.attach_result(*args, "--dry-run")
                self.assertEqual(result.error["code"], "invalid_value")
            with mock.patch.object(units.sys.stdin, "isatty", return_value=False):
                self.assertEqual(self.attach_result("worker", "--shell").error["code"], "no_tty")
        with mock.patch.object(units, "find", return_value=Unit(name="worker", host="local", dir=str(self.root / "missing"))):
            self.assertEqual(self.attach_result("worker", "--shell", "--dry-run").error["code"], "invalid_value")

    def test_plain_shell_remote_routes_cli_flag_with_tty(self):
        spec, ns = main.parse(["attach", "box-a:worker", "--shell"])
        ctx = main.make_ctx(spec, ns, json_mode=True, overrides=self.overrides)
        with mock.patch.object(main.sys.stdin, "isatty", return_value=True), mock.patch.object(transport, "ssh_argv", return_value=["ssh", "-t", "fixture"]) as ssh:
            result, _ = main._run(spec, ns, ctx)
        self.assertTrue(result.ok, result.error)
        self.assertIn("--shell", ssh.call_args.args[2])
        self.assertTrue(ssh.call_args.kwargs["tty"])

    def test_catalog_choices_are_fetched_once_and_include_base_roles(self):
        calls = []
        with mock.patch.object(catalog, "_expand_dynamic", side_effect=lambda name, ctx: calls.append(name) or []):
            doc = catalog.to_json(self.ctx)
        self.assertEqual(len(calls), len(set(calls)))
        start = next(c for c in doc["commands"] if c["path"] == ["start"])
        self.assertEqual(next(a for a in start["args"] if a["name"] == "role")["choices"], list(catalog.ROLE_BASE))

    def test_unknown_config_warns_on_every_envelope(self):
        self.cfg.raw["future"] = {}
        result = self.dispatch("version")
        self.assertTrue(result.ok)
        self.assertIn("unknown_config_key", [w["code"] for w in result.warnings])

    def test_doctor_and_raw_get_survive_broken_config(self):
        store.write_text(paths.config_file(), "{broken")
        result = main.dispatch(["doctor"], {"host_id": "local", "caller": self.ctx.caller})
        # The report is complete; its failing verdict is the exit code (6 requirement_missing).
        self.assertEqual((result.ok, result.exit_code, result.error["code"]), (False, 6, "requirement_missing"))
        self.assertIn("config.invalid", [c["id"] for c in result.data["checks"]])
        self.assertEqual(result.data["verdict"], "fail")
        result = main.dispatch(["config", "get", "--raw"], {"host_id": "local"})
        self.assertTrue(result.ok, result.error)

    def test_skill_print_json_uses_an_envelope(self):
        self.ctx.json = True
        with mock.patch.object(transport, "call", return_value=Envelope("guide", "local", data={"text": "skill text"})):
            result = skill.install(self.ctx, "print")
        self.assertEqual(result["text"], "skill text")
        self.assertIsNone(self.ctx.raw_output)

    def test_peek_renders_contract_lines_and_static_skill_is_explicit(self):
        self.assertEqual(text.render("peek", {"lines": ["one", "two"]}), "one\ntwo")
        self.assertIn("live hosts, roles, tiers", guide._plugin_skill())


class TestConfigHardening(Isolated):
    def test_config_edits_and_push_dry_run_do_not_write_or_mutate(self):
        self.ctx.dry_run = True
        before = copy.deepcopy(self.cfg.raw)
        with mock.patch.object(config, "_push", side_effect=AssertionError("no push")):
            for remove in (False, True):
                fn = config.cmd_config_unset if remove else config.cmd_config_set
                result = fn(self.ctx, Namespace(key="history.keep", value="7", host=None))
                self.assertTrue(result["dry_run"])
            self.assertTrue(config.cmd_config_push(self.ctx, Namespace(host=None))["dry_run"])
        self.assertEqual(self.cfg.raw, before)
        self.assertFalse(paths.config_file().exists())

    def test_host_dry_run_does_not_mutate_cached_inventory(self):
        self.ctx.dry_run = True
        before = copy.deepcopy(self.cfg.raw)
        result = hosts.add(self.ctx, "box-c", "box-c", {"slots": 4}, deploy=False)
        self.assertEqual(result["host"]["slots"], 4)
        self.assertEqual(self.cfg.raw, before)

    def test_invalid_config_shapes_are_reported_without_exceptions(self):
        for raw in ({"self": [], "hosts": {}}, {"tiers": {"custom": {"codex": "bad"}}}, {"tiers": {"custom": {"codex": {"effort": 1}}}}, {"context": {"claude": {"limit": float("nan")}}}, {"hosts": {"local": {"min_disk_gb": float("inf")}}}):
            with self.subTest(raw=raw):
                self.assertTrue(config.validate(raw))

    def test_move_environment_overrides_are_type_checked(self):
        for value in ('"later"', "-1", "true"):
            with self.subTest(value=value), mock.patch.dict(os.environ, {"AIRSHIP_MOVE_VERIFY_S": value}), self.assertRaises(errors.AirshipError) as caught:
                config.resolved(self.cfg)
            self.assertEqual(caught.exception.code, "invalid_value")

    def test_context_null_is_a_valid_authored_value(self):
        config.set_(self.cfg, "context.claude.limit_pct", None)
        self.assertIsNone(config.get(self.cfg, "context.claude.limit_pct"))

    def test_permission_push_audit_matches_the_public_schema(self):
        before = inventory.host_doc(self.cfg, "local")
        config._apply(before)
        self.cfg.raw["hosts"]["local"]["permissions"] = {"mode": "auto"}
        config._apply(inventory.host_doc(self.cfg, "local"))
        schema = catalog.load_schema("audit")
        self.assertEqual(util.schema_errors(schema, store.read_jsonl(paths.audit_file())[-1]), [])

    def test_local_push_applies_permission_change_effects(self):
        self.cfg.raw["hosts"] = {"local": {}}
        config.save(self.cfg)
        config._apply(inventory.host_doc(self.cfg, "local"))
        self.cfg.raw["hosts"]["local"]["permissions"] = {"mode": "auto"}
        config.save(self.cfg)
        with mock.patch("airship.core.units.list_units", return_value=[]), mock.patch("airship.core.permissions._apply_pending") as apply, mock.patch("airship.core.notify._deliver_event") as deliver:
            self.assertEqual(config._push(self.cfg)["stale"], [])
        self.assertEqual(apply.call_args.args[2:4], ("ask", "auto"))
        deliver.assert_called_once()

    def test_resolved_config_rejects_unknown_host(self):
        result = self.dispatch("config", "get", "--resolved", "--host", "absent")
        self.assertEqual(result.exit_code, 4)

    def test_synthetic_roster_entries_still_warn_when_configuring_models(self):
        self.cfg.raw["hosts"] = {"local": {}}
        listed = Envelope("models ls", "local", data={"hosts": [{"runtimes": {"codex": {"models": [{"id": "fixture-choice", "sources": ["config"]}]}}}]})
        with mock.patch.object(transport, "call", return_value=listed):
            result = self.dispatch("config", "set", "models.codex.lane.model", "fixture-choice")
        self.assertTrue(result.ok, result.error)
        self.assertIn("model_unverified", [w["code"] for w in result.warnings])

    def test_local_deploy_preserves_permission_policy(self):
        self.cfg.raw["hosts"] = {"local": {"permissions": {"mode": "unattended"}}}
        config.save(self.cfg)
        with mock.patch.object(hosts, "_archive", return_value=b"fixture"), mock.patch.object(loader, "sync", return_value={}), mock.patch("airship.install.init.init", return_value={}) as initialize:
            hosts.deploy(self.ctx, "local")
        self.assertEqual(initialize.call_args.kwargs["permissions"], "unattended")

    def test_permission_preview_needs_no_phrase_and_has_a_plan(self):
        with mock.patch("airship.core.units.list_units", return_value=[]):
            result = self.dispatch("host", "set", "local", "--unattended", "on", "--dry-run")
        self.assertTrue(result.ok, result.error)
        self.assertEqual((result.data["from"], result.data["to"]), ("ask", "unattended"))
        self.assertIn("affected_units", result.data)
        self.assertFalse(paths.config_file().exists())
        self.assertFalse(store.lock_path(paths.config_file()).exists())

    def test_init_rerun_preserves_choices_and_explicit_options_change_them(self):
        self.cfg.raw["hosts"] = {"local": {"permissions": {"mode": "unattended"}}}
        config.save(self.cfg)
        result = self.dispatch("init", "--no-scheduler")
        self.assertTrue(result.ok, result.error)
        self.assertEqual(result.data["permissions"]["mode"], "unattended")
        self.assertEqual(result.data["framework"], "none")
        result = self.dispatch("init", "--no-scheduler", "--framework", "default")
        self.assertTrue(result.ok, result.error)
        self.assertEqual(config.get(config.load(), "framework"), "default")


class TestFrameworkHardening(Isolated):
    def test_show_named_entries_and_repeated_partial_blocks(self):
        self.cfg.raw["framework"] = "default"
        result = self.dispatch("framework", "show", "--resolved", "--block", "roles.build")
        self.assertTrue(result.ok, result.error)
        self.assertIn("build", result.data["resolved"]["roles"])
        result = loader.new("mine", blocks=["roles.build", "roles.review", "brief.role", "brief.pipeline", "ticks.idle"])
        doc = json.loads(Path(result["path"], "framework.json").read_text())
        self.assertEqual(set(doc["roles"]), {"build", "review"})
        self.assertEqual([s["id"] for s in doc["brief"]["sections"]], ["role", "pipeline"])
        self.assertEqual(doc["ticks"]["checks"][0]["id"], "idle")
        self.assertEqual(loader.validate(result["path"]).verdict, "ok")

    def test_bad_partial_entry_leaves_no_scaffold(self):
        with self.assertRaises(errors.AirshipError):
            loader.new("mine", blocks=["roles.build", "brief.missing"])
        self.assertFalse((paths.frameworks_dir() / "mine").exists())

    def test_eject_applies_active_config_overrides(self):
        self.cfg.raw.update(framework="default", framework_overrides={"roles": {"review": None}}, framework_settings={"merge.mode": "ask"})
        config.save(self.cfg)
        result = loader.eject()
        fw = loader.load({"framework": result["path"]})
        self.assertNotIn("review", fw.roles)
        self.assertEqual(fw.setting_values["merge.mode"], "ask")

    def test_all_eight_blocks_can_be_replaced_independently(self):
        for block in loader.m.BLOCKS:
            with self.subTest(block=block):
                self.child("replace-" + block, **{block: {"$replace": True}})
                fw = loader.load({"framework": "replace-" + block})
                self.assertIsNone(fw.broken, fw.warnings)
                if block != "roles":
                    self.assertIn("build", fw.roles)
                if block != "tiers":
                    self.assertIn("balanced", fw.tiers.levels)

    def test_bad_manifest_types_and_invalid_utf8_are_framework_errors(self):
        for i, entries in enumerate(({"name": []}, {"settings": []}, {"tiers": {"levels": {"odd": "bad"}}}, {"roles": {"build": {"permissions": "bad"}}})):
            p = self.child("bad-" + str(i), **entries)
            result = self.dispatch("framework", "show", str(p))
            self.assertEqual((result.exit_code, result.error["code"]), (14, "framework_invalid"))
        p = self.child("bytes")
        (p / "framework.json").write_bytes(b"\xff")
        self.assertEqual(loader.load({"framework": str(p)}).broken, "framework_invalid")

    def test_invalid_repo_overlay_is_ignored_without_losing_the_framework(self):
        def git(repo, *argv):
            if argv[0] == "show":
                return util.Proc(0, '{"roles":[]}', "")
            return util.Proc(0, "base\n", "")
        with mock.patch("airship.repo.git.git", side_effect=git):
            fw = loader.load({}, repo=str(self.root))
        self.assertIsNone(fw.broken, fw.warnings)
        self.assertIn("build", fw.roles)
        self.assertIn("ignored", fw.warnings[0]["message"])
        with self.assertRaises(errors.AirshipError) as caught:
            loader._receive_sync([])
        self.assertEqual(caught.exception.code, "framework_invalid")

    def test_settings_reads_return_inherited_defaults_and_write_dry_run_is_safe(self):
        self.cfg.raw["framework"] = "default"
        result = self.dispatch("framework", "settings", "merge.mode")
        self.assertEqual(result.data["value"], "auto")
        result = self.dispatch("framework", "settings", "merge.mode", "ask", "--dry-run")
        self.assertTrue(result.ok, result.error)
        self.assertFalse(paths.config_file().exists())
        self.assertEqual(self.dispatch("framework", "settings", "--dry-run").exit_code, 2)
        self.assertFalse(catalog.find("framework settings").agent_safe)

    def test_describe_resolves_runtime_defaults(self):
        self.cfg.raw["defaults"] = {"lane_runtime": "claude", "orchestrator_runtime": "codex"}
        rows = loader.describe(loader.load({}), self.cfg)["roles"]
        self.assertEqual(next(r["runtime"] for r in rows if r["name"] == "build"), "claude")
        self.assertEqual(next(r["runtime"] for r in rows if r["name"] == "orchestrator"), "codex")

    def test_invalid_role_reference_uses_invalid_ref(self):
        self.cfg.raw["framework"] = "default"
        result = self.dispatch("lane", "review", "bad")
        self.assertEqual((result.exit_code, result.error["code"]), (2, "invalid_ref"))

    def test_lane_templates_see_lane_caps(self):
        self.child(roles={"sample": {"kind": "lane", "ref": {"type": "none"}, "name": "sample", "runtime": "none", "run": "$base/bin/gate.py"}}, brief={"$replace": True, "sections": [{"id": "cap", "file": "cap.md", "for": ["lane"]}]})
        p = paths.frameworks_dir() / "mine"
        (p / "cap.md").write_text("{{unit.caps.oneshot}}/{{unit.caps.inbox}}/{{unit.caps.refresh}}")
        self.ctx.set("fw", loader.load({"framework": "mine"}))
        with mock.patch("airship.repo.identity.identity", return_value={"name": "app"}):
            spec = roles.compile_role(self.ctx, "sample", None, {})
        self.assertEqual(spec.brief, "true/false/false")

    def test_validation_checks_executables_names_and_parent_unknown_keys(self):
        p = self.child("bad-shell", roles={"sample": {"kind": "lane", "name": "bad.name", "run": "run.sh"}})
        (p / "run.sh").write_text("echo unsafe")
        report = loader.validate(str(p))
        self.assertEqual(report.verdict, "fail")
        self.assertIn("framework.executable", [c.id for c in report.checks])
        self.child("parent", future_field={})
        child = self.child("leaf", extends="parent")
        self.assertEqual(loader.validate(str(child), strict=True).verdict, "fail")

    def test_deep_validation_uses_disposable_home_and_no_real_state_lock(self):
        p = self.child("deep", roles={"$replace": True}, tiers={"$replace": True}, brief={"$replace": True}, ticks={"$replace": True}, refresh={"$replace": True}, move={"$replace": True}, skills={"$replace": True}, status={"exec": "hook.py"})
        (p / "hook.py").write_text('import json,os,pathlib,sys\nr=json.load(sys.stdin)\npathlib.Path(os.environ["AIRSHIP_HOME"],"touched").write_text("scratch")\nprint(json.dumps({"api":1,"ok":True,"result":{"hooks":[]}}))\n')
        before = os.environ["AIRSHIP_HOME"]
        self.assertEqual(loader.validate(str(p), deep=True).verdict, "ok")
        self.assertEqual(os.environ["AIRSHIP_HOME"], before)
        self.assertFalse((paths.home() / "touched").exists())
        self.assertFalse((paths.state_dir() / "framework").exists())

    def test_hook_identity_can_resolve_in_callback(self):
        fw = loader.load({})
        self.assertIsNone(loader.load({"framework": fw.identity}).broken)

    def test_role_value_flags_before_reference(self):
        p = self.child(roles={"sample": {"kind": "lane", "ref": {"type": "text"}, "name": "sample", "flags": [{"name": "label", "type": "string"}, {"name": "urgent", "type": "bool"}]}})
        self.cfg.raw["framework"] = str(p)
        result = Unit("sample", "local", role="lane")
        with mock.patch("airship.repo.identity.identity", return_value={}), mock.patch("airship.core.units.start", return_value=result) as launch:
            env = self.dispatch("lane", "sample", "--label", "value", "--urgent", "task reference")
        self.assertTrue(env.ok, env.error)
        metadata = launch.call_args.args[1].worktree
        self.assertEqual(metadata["ref"], "task reference")
        self.assertEqual(metadata["flags"], {"label": "value", "urgent": True})

    def test_ejected_tick_keeps_its_prompt_dependency(self):
        result = loader.eject("default")
        p = Path(result["path"])
        self.assertTrue((p / "prompts/tick-idle.md").exists())
        fw = loader.load({"framework": str(p)})
        tick = next(t for t in fw.ticks.checks if t.id == "idle")
        response = hooks.call(fw, tick.exec, "tick.check:idle", {"units": [{"name": "planner", "role": "orchestrator", "activity": "idle", "since": 1}], "all": {"hosts": []}}, timeout=5)
        self.assertIn("oldest open PR", response["actions"][0]["text"])


class TestInstallFailureHardening(Isolated):
    def test_uninstall_removes_new_skill_parent_directories(self):
        generated = Envelope("guide", "local", data={"text": "skill"})
        with mock.patch.object(transport, "call", return_value=generated):
            first = skill.install(self.ctx, "claude")
            skill.install(self.ctx, "claude")
        row = store.read_json(paths.install_file())["outside"][0]
        self.assertTrue(row["created_parents"])
        okay, _ = uninstall._reverse(row, False)
        self.assertTrue(okay)
        self.assertFalse(Path(first["files"][0]).exists())
        self.assertFalse((self.root / ".claude").exists())

    def test_uninstall_keeps_preexisting_runtime_and_trust(self):
        runtime = self.root / ".claude"
        runtime.mkdir()
        generated = Envelope("guide", "local", data={"text": "skill"})
        with mock.patch.object(transport, "call", return_value=generated):
            skill.install(self.ctx, "claude")
        row = store.read_json(paths.install_file())["outside"][0]
        uninstall._reverse(row, False)
        self.assertTrue(runtime.exists())
        p = self.root / ".claude.json"
        store.write_json(p, {"projects": {"owned": {"hasTrustDialogAccepted": True}}})
        self.assertFalse(uninstall._trust({"path": str(p), "key": "owned", "previous": True}, False))
        self.assertTrue(store.read_json(p)["projects"]["owned"]["hasTrustDialogAccepted"])

    def test_plugin_shim_expands_custom_home(self):
        root = self.root / "custom state"
        binary = root / "bin/airship"
        binary.parent.mkdir(parents=True)
        binary.write_text('#!/bin/sh\nprintf "%s\\n" "$1"\n')
        binary.chmod(0o700)
        cp = subprocess.run(["sh", str(ROOT / "integrations/claude-plugin/bin/airship"), "argument"], env={**os.environ, "AIRSHIP_HOME": "~/custom state"}, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=5)
        self.assertEqual((cp.returncode, cp.stdout), (0, "argument\n"))

    def test_failed_tour_has_nonzero_cli_exit_and_valid_events(self):
        with mock.patch("airship.core.units.start", side_effect=errors.no_capacity("no slot")):
            events = []
            result = self.dispatch("tour", emit=events.append)
        self.assertEqual(result.exit_code, 3)
        self.assertFalse(result.data["steps"][0]["ok"])
        schema = catalog.load_schema("event")
        self.assertEqual(util.schema_errors(schema, {"schema": "airship/v1", "command": "tour", "host": "local", "event": events[0]}), [])

    def test_runner_setup_failure_writes_result(self):
        unit = self.root / "unit"
        unit.mkdir()
        spec = unit / "spec.json"
        spec.write_text(json.dumps({"name": "lane-fixture", "cwd": str(self.root), "base": "missing", "repo": {}}))
        env = {**os.environ, "AIRSHIP_UNIT_DIR": str(unit), "AIRSHIP_SPEC": str(spec)}
        cp = subprocess.run([sys.executable, str(ROOT / "airship/data/frameworks/default/bin/build.py")], env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=10)
        self.assertEqual(cp.returncode, 1)
        self.assertEqual(store.read_json(unit / "result.json")["status"], "failed")


class TestTransportHardening(unittest.TestCase):
    def setUp(self):
        from tests.unit import test_config_install_transport as fixtures
        fixtures.TestTransport.setUp(self)

    def test_json_is_before_command_separator(self):
        argv = ["lane", "run", "task", "--", "tool", "--json"]
        result = transport.call(self.cfg, "box-a", ["echo", *argv])
        self.assertTrue(result.ok, result.error)
        self.assertEqual(result.data["args"], ["echo", "lane", "run", "task", "--json", "--", "tool", "--json"])

    def test_version_skew_is_classified_for_all_callers(self):
        raw = Envelope("version", "box-a", data={}).to_json()
        raw["schema"] = "airship/v2"
        result = transport._decode("box-a", ["version"], json.dumps(raw).encode(), 0)
        self.assertEqual((result.exit_code, result.error["code"]), (6, "version_skew"))

    def test_duplicate_final_and_malformed_errors_are_unreachable(self):
        for error in ([], "invalid", {"kind": "wrong"}):
            raw = {"schema": "airship/v1", "ok": False, "command": "echo", "host": "box-a", "error": error}
            result = transport._decode("box-a", ["echo"], json.dumps(raw).encode(), 1)
            self.assertEqual(result.exit_code, 7)
        p = self.root / "box-a/.airship/bin/airship"
        p.write_text(f'#!{sys.executable}\nimport json\nx={{"schema":"airship/v1","ok":True,"command":"echo","host":"box-a","data":{{}}}}\nprint(json.dumps(x));print(json.dumps(x))\n')
        result = transport.stream(self.cfg, "box-a", ["echo"], on_event=lambda e: None, timeout=5)
        self.assertEqual(result.exit_code, 7)
