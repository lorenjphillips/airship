"""cli/main.py: parsing, envelopes, exit codes, never prompting.

Subprocess cases run with stdin closed (or an open pipe nobody writes), no controlling
terminal (start_new_session) and a timeout, so a prompt would show up as a timeout.
"""

import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from airship import config, errors, inventory, paths, store, util
from airship.cli import catalog, main
from airship.framework.model import Framework
from airship.host import platform
from airship.model import Caller

ROOT = Path(__file__).resolve().parents[2]


def run_cli(*args, env=None, stdin=subprocess.DEVNULL, timeout=30):
    e = {k: v for k, v in os.environ.items() if not k.startswith("AIRSHIP_")}
    e.update(env or {})
    return subprocess.run([sys.executable, "-m", "airship", *args], cwd=ROOT, env=e,
                          stdin=stdin, capture_output=True, text=True, timeout=timeout,
                          start_new_session=True)


SAMPLE_BY_TYPE = {"target": "box-a:planner", "host": "box-a", "path": "/tmp", "int": "1",
                  "duration": "5", "tokens": "350k", "json": "1", "string": "x"}
REQUIRED_FLAG_VALUES = {"--to": "box-b", "--until": "idle", "--question": "q", "--rec": "r",
                        "--ssh": "box-b"}
GROUP_SAMPLES = {"input": ["--text", "hi"], "target": ["--claude"], "prompt": ["--prompt", "hi"], "key": ["--remove"]}


def sample_argv(spec):
    argv = list(spec.path)
    for a in spec.args:
        if a.positional and a.required and a.type != "argv":
            argv.append(a.choices[0] if a.choices else SAMPLE_BY_TYPE.get(a.type, "x"))
        elif not a.positional and a.required:
            argv += [a.flags[0], REQUIRED_FLAG_VALUES.get(a.flags[0], a.choices[0] if a.choices else SAMPLE_BY_TYPE.get(a.type, "x"))]
    for g in spec.required_groups:
        argv += GROUP_SAMPLES[g]
    if any(a.type == "argv" for a in spec.args):
        argv += ["--", "true"]
    return argv


class InProcess(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.env = mock.patch.dict(os.environ, {"AIRSHIP_HOME": self.tmp.name})
        self.env.start()
        for k in ("AIRSHIP_JSON", "AIRSHIP_FORWARDED", "AIRSHIP_TEST"):
            os.environ.pop(k, None)

    def tearDown(self):
        self.env.stop()
        self.tmp.cleanup()

    def dispatch(self, argv):
        return main.dispatch(argv, {"caller": Caller(), "fw": Framework.none()})


class TestDispatchEveryCommand(InProcess):
    """S15-style: every envelope command, with sample args, returns a schema-valid envelope
    whose exit code matches its error kind and is never internal."""

    def test_every_command(self):
        env_schema = catalog.load_schema("envelope")
        for spec in catalog.COMMANDS:
            if not spec.envelope:
                continue
            argv = sample_argv(spec)
            argv = [self.tmp.name if arg == "/tmp" else arg for arg in argv]
            if spec.accepts_dry_run:
                argv.append("--dry-run")
            if spec.path == ("init",):
                argv.append("--no-scheduler")
            with self.subTest(command=spec.name, argv=argv):
                env = self.dispatch(argv)
                j = env.to_json()
                self.assertEqual(util.schema_errors(env_schema, j), [])
                self.assertEqual(j["command"], spec.name)
                if not env.ok:
                    kind = j["error"]["kind"]
                    self.assertEqual(env.exit_code, errors.EXIT[kind])
                    self.assertEqual(errors.KIND_OF_CODE[j["error"]["code"]], kind)
                    self.assertNotEqual(kind, "internal", j["error"])

    def test_read_outputs_validate(self):
        for argv in (["version"], ["commands"], ["commands", "--all"], ["help"], ["help", "move", "check"],
                     ["guide"], ["guide", "--for", "lane"], ["schema"]):
            spec, _ = catalog.match(argv)
            with self.subTest(argv=argv):
                env = self.dispatch(argv)
                self.assertTrue(env.ok, env.error)
                doc = catalog.load_schema(spec.output_schema)
                key = "data_" + "_".join(spec.path)
                self.assertEqual(util.schema_errors(doc["$defs"][key], env.data, root=doc), [])


class TestParsing(InProcess):
    def test_globals_before_and_after(self):
        spec, ns = main.parse(["--json", "--host", "box-b", "status", "--brief"])
        self.assertEqual((spec.name, ns.json, ns.host, ns.brief), ("status", True, "box-b", True))
        spec, ns = main.parse(["status", "-q", "--host=box-b"])
        self.assertEqual((ns.quiet, ns.host), (True, "box-b"))

    def test_help_flag_becomes_help(self):
        spec, ns = main.parse(["move", "check", "-h"])
        self.assertEqual((spec.name, ns.command), ("help", ["move", "check"]))
        spec, ns = main.parse([])
        self.assertEqual((spec.name, ns.command), ("help", []))

    def test_argv_after_double_dash(self):
        spec, ns = main.parse(["lane", "run", "t1", "--weight", "heavy", "--", "sh", "-c", "exit 0"])
        self.assertEqual((ns.name, ns.weight, ns.argv), ("t1", "heavy", ["sh", "-c", "exit 0"]))

    def test_lane_role_flags_pass_through(self):
        spec, ns = main.parse(["lane", "build", "42", "--draft", "--tier", "best"])
        self.assertEqual((ns.role, ns.ref, ns.tier, ns.extra), ("build", "42", "best", ["--draft"]))
        spec, ns = main.parse(["lane", "gate", "--prs=12,15"])
        self.assertEqual((ns.role, ns.ref, ns.extra), ("gate", None, ["--prs=12,15"]))
        spec, ns = main.parse(["lane", "build", "42", "--labels", "a,b"])
        self.assertEqual(ns.extra, ["--labels", "a,b"])

    def test_alias_defaults(self):
        spec, ns = main.parse(["lane", "ls"])
        self.assertEqual((spec.handler, ns.role), ("airship.core.status:cmd_ls", "lane"))

    def test_usage_errors(self):
        for argv, code in ((["nope"], "bad_args"), (["status", "--bogus"], "bad_args"),
                           (["send", "x"], "bad_args"), (["--weird", "status"], "bad_args"),
                           (["send", "x", "--text", "a", "--stdin"], "bad_args")):
            with self.subTest(argv=argv), self.assertRaises(errors.AirshipError) as cm:
                main.parse(argv)
            self.assertEqual(cm.exception.code, code)

    def test_global_flag_rules(self):
        for argv in (["status", "--dry-run"], ["start", "x", "--host", "all"],
                     ["status", "--host", "auto"], ["move", "x", "--to", "b", "--host", "c"],
                     ["start", "x", "--host", "Not_A_Host"]):
            with self.subTest(argv=argv):
                env = self.dispatch(argv)
                self.assertEqual(env.exit_code, 2, env.error)

    def test_service_errors_use_registered_codes(self):
        env = self.dispatch(["start", "w1"])
        self.assertEqual((env.exit_code, env.error["code"]), (4, "runtime_not_installed"))
        env = self.dispatch(["answer", "d-7f3a2c91be04", "--accept", "--operator"])
        self.assertEqual((env.exit_code, env.error["code"]), (4, "decision_not_found"))

    def test_unexpected_exception_is_internal_with_log(self):
        def boom(ctx, a):
            raise RuntimeError("kaput")
        with mock.patch("airship.cli.main.resolve_handler", return_value=boom):
            env = self.dispatch(["version"])
        self.assertEqual((env.exit_code, env.error["code"]), (1, "internal"))
        self.assertIn("log", env.error["details"])

    def test_handler_errors_keep_partial_data(self):
        def timeout(ctx, a):
            raise errors.not_ready("timed out", "timeout", data={"met": False})
        with mock.patch("airship.cli.main.resolve_handler", return_value=timeout):
            env = self.dispatch(["version"])
        self.assertEqual((env.exit_code, env.data), (5, {"met": False}))

    def test_operator_check_runs_before_handler(self):
        seen = []
        with mock.patch("airship.core.policy.require_operator",
                        side_effect=lambda ctx, flag: seen.append(flag)), \
                mock.patch("airship.cli.main.resolve_handler", return_value=lambda c, a: {"ok": 1}):
            self.dispatch(["answer", "d-7f3a2c91be04", "--accept"])
            self.dispatch(["uninstall"])
            self.dispatch(["dialog", "x"])
            self.dispatch(["dialog", "x", "--choose", "1", "--fingerprint", "f", "--operator"])
            self.dispatch(["evacuate", "box-a"])
            self.dispatch(["evacuate", "box-a", "--when", "now"])
            self.dispatch(["host", "set", "box-a", "--slots", "3"])
            self.dispatch(["host", "set", "box-a", "--permissions", "ask"])
            self.dispatch(["init"])
            self.dispatch(["init", "--permissions", "auto"])
        # answer (no --operator) → False; uninstall → True (no flag needed); dialog read → no check;
        # dialog --choose --operator → True; evacuate idle → no check; --when now → False;
        # host set --slots → no check; --permissions → True (phrase checked by the handler);
        # init (ask) → no check; init --permissions auto → True
        self.assertEqual(seen, [False, True, True, False, True, True])

    def test_raw_schema_output(self):
        env = self.dispatch(["schema", "envelope", "--raw"])
        self.assertEqual(env.data["$id"], "airship/v1/envelope")


class TestMainEnvironment(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.enterContext(mock.patch.dict(os.environ, {
            "HOME": self.tmp.name,
            "AIRSHIP_HOME": str(Path(self.tmp.name) / "airship"),
            "PATH": "/usr/bin:/bin",
        }))
        self.enterContext(mock.patch("sys.stdin", self.enterContext(open(os.devnull))))
        self.stdout = self.enterContext(mock.patch("sys.stdout", new_callable=io.StringIO))

    def test_common_prefixes_precede_inherited_path(self):
        with mock.patch.object(platform, "setup_env", wraps=platform.setup_env) as setup:
            self.assertEqual(main.main(["version", "--json"]), 0)
        setup.assert_called_once()
        entries = os.environ["PATH"].split(os.pathsep)
        prefixes = [os.path.expanduser(p) for p in platform.COMMON_PREFIXES]
        self.assertEqual(entries[:len(prefixes)], prefixes)
        self.assertLess(entries.index(prefixes[-1]), entries.index("/usr/bin"))
        self.assertLess(entries.index("/usr/bin"), entries.index("/bin"))
        self.assertTrue(json.loads(self.stdout.getvalue())["ok"])

    def test_controller_extra_path_is_first(self):
        store.write_json(paths.config_file(), {
            "self": "local", "hosts": {"local": {"extra_path": ["/opt/example/bin"]}},
        })
        self.assertEqual(main.main(["version", "--json"]), 0)
        self.assertEqual(os.environ["PATH"].split(os.pathsep)[0], "/opt/example/bin")

    def test_worker_extra_path_is_first(self):
        cfg = config.Config(raw={"self": "local", "hosts": {
            "local": {}, "box-a": {"extra_path": ["/opt/example/bin"]},
        }})
        store.write_json(paths.host_file(), inventory.host_doc(cfg, "box-a"))
        self.assertEqual(main.main(["version", "--json"]), 0)
        self.assertEqual(os.environ["PATH"].split(os.pathsep)[0], "/opt/example/bin")
        self.assertEqual(json.loads(self.stdout.getvalue())["host"], "box-a")

    def test_invalid_config_keeps_error_envelope(self):
        store.write_json(paths.config_file(), {"hosts": []})
        self.assertEqual(main.main(["version", "--json"]), 2)
        result = json.loads(self.stdout.getvalue())
        self.assertFalse(result["ok"])
        self.assertEqual(result["command"], "version")
        self.assertEqual(result["error"]["kind"], "usage")
        self.assertEqual(result["error"]["code"], "config_invalid")
        self.assertEqual(os.environ["PATH"].split(os.pathsep)[0], platform.COMMON_PREFIXES[0])


class TestSubprocess(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.env = {"AIRSHIP_HOME": self.tmp.name}

    def tearDown(self):
        self.tmp.cleanup()

    def test_version_json_and_env_default(self):
        cp = run_cli("version", "--json", env=self.env)
        self.assertEqual(cp.returncode, 0, cp.stderr)
        self.assertEqual(json.loads(cp.stdout)["data"]["schema"], "airship/v1")
        cp = run_cli("version", env={**self.env, "AIRSHIP_JSON": "1"})
        self.assertTrue(json.loads(cp.stdout)["ok"])

    def test_exit_codes_and_stderr(self):
        cp = run_cli("nope", "--json", env=self.env)
        self.assertEqual(cp.returncode, 2)
        self.assertEqual(json.loads(cp.stdout)["error"]["code"], "bad_args")
        cp = run_cli("start", "w1", env=self.env)
        self.assertEqual((cp.returncode, cp.stdout), (4, ""))
        self.assertIn("not installed", cp.stderr)

    def test_never_reads_stdin(self):
        for args in (["commands", "--json"], ["start", "w1", "--json"], ["guide"]):
            with self.subTest(args=args):
                cp = run_cli(*args, env=self.env, stdin=subprocess.PIPE, timeout=20)
                self.assertEqual(cp.returncode, 4 if args[0] == "start" else 0, cp.stdout + cp.stderr)

    def test_hook_is_silent_and_exits_zero(self):
        cp = run_cli("hook", "claude", "Stop", env=self.env)
        self.assertEqual((cp.returncode, cp.stdout), (0, ""))

    def test_text_mode(self):
        cp = run_cli(env=self.env)
        self.assertEqual(cp.returncode, 0)
        self.assertIn("Discover", cp.stdout)
        self.assertNotIn("_move", cp.stdout)
        cp = run_cli("help", "send", env=self.env)
        self.assertIn("usage: airship send <target> (--text T | --file F | --stdin)", cp.stdout)
        cp = run_cli("schema", "unit", "--raw", env=self.env)
        self.assertEqual(json.loads(cp.stdout)["$id"], "airship/v1/unit")

    def test_guide_formats(self):
        cp = run_cli("guide", env=self.env)
        self.assertTrue(cp.stdout.startswith("# airship guide"))
        self.assertLessEqual(len(cp.stdout.splitlines()), 300)
        self.assertIn("airship send", cp.stdout)
        cp = run_cli("guide", "--format", "skill", env=self.env)
        self.assertTrue(cp.stdout.startswith("---\nname: airship\n"))
        cp = run_cli("guide", "--format", "agents-md", "--json", env=self.env)
        data = json.loads(cp.stdout)["data"]
        self.assertEqual(data["format"], "agents-md")
        self.assertLess(len(data["text"].splitlines()), 15)
