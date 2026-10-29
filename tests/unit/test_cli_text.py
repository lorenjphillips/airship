"""Text mode: renderers, `-q`/`-v`, the `--version` alias and duration flags (never a contract)."""
import io
import os
import tempfile
import unittest
from unittest import mock

from airship import errors, util
from airship.cli import catalog, guide, main, text
from airship.context import Ctx
from airship.framework.model import Framework
from airship.model import Caller


class TestParsing(unittest.TestCase):
    def test_version_flag_aliases_version_command(self):
        for argv in (["--version"], ["-V"], ["--version", "--json"], ["--json", "-V"]):
            with self.subTest(argv=argv):
                spec, ns = main.parse(argv)
                self.assertEqual(spec.name, "version")
                self.assertEqual(ns.json, "--json" in argv)
        with self.assertRaises(errors.AirshipError) as cm:
            main.parse(["-V", "status"])
        self.assertEqual(cm.exception.code, "bad_args")
        self.assertIn("--version", [f for a in catalog.GLOBAL_FLAGS for f in a.flags])

    def test_version_flag_dispatches_like_version(self):
        with tempfile.TemporaryDirectory() as home, mock.patch.dict(os.environ, {"AIRSHIP_HOME": home}):
            alias = main.dispatch(["--version"])
            plain = main.dispatch(["version"])
        self.assertTrue(alias.ok and plain.ok)
        self.assertEqual(alias.data, plain.data)
        self.assertEqual(alias.command, "version")

    def test_every_duration_flag_parses_to_seconds(self):
        seen = 0
        for spec in catalog.COMMANDS:
            for arg in spec.args:
                if arg.type != "duration" or arg.positional:
                    continue
                seen += 1
                parser = catalog.build_parser(spec)
                sample = [f for f in ("--to", "--until") if any(f in a.flags for a in spec.args if a.required)]
                argv = [p for p in ("x",) if any(a.positional and a.required for a in spec.args)]
                argv += [tok for f in sample for tok in (f, "b" if f == "--to" else "idle")]
                with self.subTest(command=spec.name, flag=arg.flags[-1]):
                    ns = parser.parse_args(argv + [arg.flags[-1], "20"])
                    self.assertEqual(getattr(ns, arg.name), 20.0)
                    ns = parser.parse_args(argv + [arg.flags[-1], "2m"])
                    self.assertEqual(getattr(ns, arg.name), 120.0)
                    with self.assertRaises(errors.AirshipError) as cm:
                        parser.parse_args(argv + [arg.flags[-1], "soon"])
                    self.assertEqual(cm.exception.code, "bad_args")
        self.assertGreaterEqual(seen, 4)


class TestRenderers(unittest.TestCase):
    def test_full_access_display_keeps_wire_values_and_undo_commands(self):
        plan = {"host": "box-a", "from": "ask", "to": "unattended", "apply": "idle",
                "undo": ["airship", "host", "set", "box-a", "--permissions", "unattended"]}
        rendered = text.render("host set", plan)
        self.assertIn("ask → Full Access", rendered)
        self.assertIn("--permissions unattended", rendered)
        self.assertEqual(plan["to"], "unattended")
        self.assertIn("Full Access", text.render("init", {"permissions": {"mode": "unattended"}}))
        self.assertIn("permissions: ask, Full Access", text.render("runtimes ls", {
            "runtimes": [{"name": "example", "permission_modes": ["ask", "unattended"]}]}))

    def test_status_shows_applied_unit_permissions_and_read_only(self):
        unit = {"name": "worker", "permissions": {"mode": "ask", "read_only": True}}
        host = {"id": "host-a", "permissions": {"mode": "unattended"}, "units": [unit]}
        rendered = text.render("status", {"hosts": [host]})
        self.assertIn("FULL ACCESS", rendered)
        self.assertIn("asks first (read-only)", rendered)
        unit["permissions"] = {"mode": "unattended", "read_only": False}
        self.assertNotIn("read-only", text.render("status", {"hosts": [host]}))

    def test_other_rows_prefer_detected_runtime_and_fall_back_to_command(self):
        rows = [{"id": "default:%7", "name": "session", "command": "zsh", "runtime": "claude",
                 "activity": "working", "cwd": "/workspace"},
                {"id": "default:%8", "command": "zsh", "runtime": "codex", "activity": "idle"},
                {"id": "default:%9", "command": "zsh", "runtime": None, "activity": "shell"},
                {"id": "default:%10", "command": "python", "activity": "running"}]
        host = {"id": "local", "other": rows}
        for label, body in (("ls", text.render("ls", {"other": rows})),
                            ("lane ls", text.render("lane ls", {"other": rows})),
                            ("status", text.render("status", {"hosts": [host]})),
                            ("watch", text.status_frame([host]))):
            with self.subTest(renderer=label):
                self.assertIn("default:%7  claude  working  /workspace", body)
                self.assertIn("default:%8  codex  idle", body)
                self.assertIn("default:%9  zsh  shell", body)
                self.assertIn("default:%10  python  running", body)
                self.assertNotIn("default:%7  zsh", body)
        out = io.StringIO()
        text.StatusFrames(out, clock=lambda: "12:00:00")({"type": "host", "host": "local", "data": host})
        self.assertIn("default:%7  claude  working", out.getvalue())

    def test_generic_lists_get_bullets_and_empties_say_none(self):
        out = text.render("anything", {"tiers": [{"name": "fast", "use": "edits"}, {"name": "best", "use": "reviews"}],
                                       "kept": [], "note": "", "undo": ["airship", "host", "set", "a", "--permissions", "ask"],
                                       "value": None, "tags": ["a", "b"]})
        self.assertIn("tiers:\n  - name: fast\n    use: edits\n  - name: best", out)
        self.assertIn("kept: (none)", out)
        self.assertIn("note: (none)", out)
        self.assertIn("undo: airship host set a --permissions ask", out)
        self.assertIn("value: -", out)
        self.assertIn("tags: a, b", out)
        paths = text.render("framework eject", {"written": ["/a/b.md", "/a/c.md"]})
        self.assertEqual(paths, "written:\n  - /a/b.md\n  - /a/c.md")

    def test_first_contact_errors_carry_hints(self):
        with tempfile.TemporaryDirectory() as home, mock.patch.dict(os.environ, {"AIRSHIP_HOME": home}):
            os.environ.pop("AIRSHIP_TEST", None)
            cases = {("ask", "--question", "q", "--rec", "r"): "as_required",
                     ("answer", "d-7f3a2c91be04", "--accept"): "operator_flag_required",
                     ("start", "demo", "--runtime", "stub"): "stub_disabled"}
            for argv, code in cases.items():
                with self.subTest(argv=argv):
                    env = main.dispatch(list(argv))
                    self.assertEqual(env.error["code"], code)
                    self.assertTrue(env.error.get("hint"), env.error)

    def test_doctor_hides_passes_unless_verbose_and_never_shows_pass_remedies(self):
        data = {"verdict": "ok", "checks": [
            {"id": "init", "level": "pass", "title": "airship is initialized", "remedy": "airship init"},
            {"id": "tmux.version", "level": "pass", "title": "tmux ≥ 3.2", "detail": "3.7"},
            {"id": "runtime.claude.login", "level": "info", "title": "claude login", "detail": "login state unknown", "remedy": "run: claude /login"},
        ]}
        plain = text.render("doctor", data)
        self.assertTrue(plain.startswith("doctor: ok · 2 check(s) passed"), plain)
        self.assertNotIn("airship is initialized", plain)
        self.assertIn("info: claude login\n    login state unknown\n    remedy: run: claude /login", plain)
        verbose = text.render("doctor", data, verbose=True)
        self.assertIn("pass: airship is initialized", verbose)
        self.assertNotIn("remedy: airship init", verbose)
        failed = text.render("doctor", {"verdict": "fail", "checks": [{"id": "x", "level": "fail", "title": "Run airship init", "remedy": "airship init"}]})
        self.assertEqual(failed, "doctor: fail (1 problem(s))\n  fail: Run airship init\n    remedy: airship init")
        self.assertIn("doctor", text.RENDER_ON_FAIL)

    def test_move_check_shows_source_and_destination_reasons(self):
        data = {"unit": "local:demo", "to": None, "verdict": "fail", "checks": [],
                "source": {"checks": [{"id": "exists", "level": "fail", "title": "exists", "remedy": "choose a unit listed by airship status"}]},
                "hosts": {"box-b": {"verdict": "fail", "headline": "no room", "checks": [{"id": "slot", "level": "fail", "title": "no free slots"}]}},
                "considered": [{"host": "box-b", "verdict": "fail", "headline": "no room"}]}
        out = text.render("move check", data)
        self.assertIn("verdict: fail · local:demo → no destination", out)
        self.assertIn("source:\n  fail: exists\n    remedy: choose a unit listed by airship status", out)
        self.assertIn("dest box-b: fail — no room\n    fail: no free slots", out)
        self.assertIn("considered: box-b (fail)", out)

    def test_init_uninstall_and_tour_summaries(self):
        init = text.render("init", {"home": "/h", "framework": "default", "permissions": {"mode": "ask", "label": "Asks first"},
                                    "files_outside_home": [], "scheduler": {"backend": None, "installed": False},
                                    "server": {"hosted_by": "cli", "service": None}, "message": None})
        self.assertEqual(init.splitlines()[0], "Initialized /h · framework default · asks first · scheduler not installed")
        self.assertIn("Next: airship doctor, then airship tour", init)
        self.assertNotIn("files_outside_home", init)
        self.assertEqual(text.render("init", {"home": "/h"}, quiet=True), "Initialized /h")
        un = text.render("uninstall", {"hosts": {"local": {"removed": ["/h"], "kept": [], "stopped_units": []}}, "unreachable": []})
        self.assertEqual(un, "local:\n  removed: /h\n  kept: none")
        un = text.render("uninstall", {"hosts": {"local": {"removed": [], "kept": [{"path": "/x", "reason": "edited", "moved_to": "/y"}], "stopped_units": ["a"]}}, "unreachable": ["box-b"]})
        self.assertIn("    /x: edited (moved to /y)", un)
        self.assertIn("stopped units: a", un)
        self.assertIn("unreachable: box-b", un)
        tour = text.render("tour", {"steps": [{"name": "start orchestrator", "ok": True, "ms": 400, "detail": "local:t-orch"},
                                             {"name": "verify delivery", "ok": True, "ms": 600, "detail": "x"}], "kept": []})
        self.assertEqual(tour, "ok: start orchestrator (400 ms)\nok: verify delivery (600 ms)\ntour passed in 1.0s")
        tour = text.render("tour", {"steps": [{"name": "start lane", "ok": False, "ms": 6, "detail": "no free slots"}], "kept": ["local:t-orch"]})
        self.assertIn("fail: start lane (6 ms) — no free slots\ntour failed after 0.0s\nkept: local:t-orch", tour)

    def test_launch_dry_run_says_would_launch_with_preflight(self):
        data = {"unit": {"id": "local:x", "runtime": "codex", "permissions": {"mode": "ask"}}, "dry_run": True,
                "preflight": [{"id": "runtime.installed", "level": "fail", "title": "codex is not installed", "remedy": "install codex"},
                              {"id": "slot", "level": "pass", "title": "slot available (0/2 used)"}]}
        out = text.render("start", data)
        self.assertTrue(out.startswith("would launch local:x · codex · asks first"), out)
        self.assertIn("  fail: codex is not installed\n    remedy: install codex", out)
        self.assertIn("plan: would not start", out)
        self.assertTrue(text.render("start", {"unit": {"id": "local:x", "runtime": "codex", "permissions": {"mode": "ask"}}}).startswith("launched local:x"))
        self.assertEqual(text.render("start", data, quiet=True), "local:x")

    def test_quiet_write_commands_print_one_line(self):
        self.assertEqual(text.render("rename", {"unit": {"id": "local:b"}, "renamed_from": "a"}, quiet=True), "renamed a → local:b")
        self.assertEqual(text.render("close", {"history": {"id": "h-1", "name": "a"}}, quiet=True), "closed a")
        self.assertEqual(text.render("models ctx", {"changed": {"context.claude.limit": None, "context.claude.limit_pct": 70}, "runtimes": {}}, quiet=True),
                         "set context.claude.limit=auto, context.claude.limit_pct=70")

    def test_tables_for_models_tiers_runtimes_and_framework(self):
        defaults = {"role_runtimes": {"orchestrator": "claude"},
                    "runtimes": {"claude": {"orchestrator": {"model": None, "effort": "medium", "ctx_window": 200000, "ctx_limit": 140000, "model_source": "runtime default"}}},
                    "problems": {"codex": "ctx_limit: invalid (too big); run airship models ctx codex auto"}}
        out = text.render("models defaults", defaults)
        self.assertIn("role runtimes: orchestrator → claude", out)
        self.assertIn("claude   orchestrator  runtime default              medium   140000/200000 runtime default", out)
        self.assertIn("codex: ctx_limit: invalid", out)
        ls = text.render("models ls", {"hosts": [{"id": "local", "runtimes": {"claude": {"installed": True, "version": "2", "logged_in": None, "remedy": "run: claude /login", "models": []}}}]})
        self.assertIn("logged in: unknown", ls)
        self.assertIn("note: no models discovered; run: claude /login, then airship models ls --refresh", ls)
        tiers = text.render("tiers ls", {"default": "balanced", "tiers": [{"name": "fast", "use": "edits", "effort": {"claude": "low", "codex": "low"}, "model": {"claude": None, "codex": None}}]})
        self.assertEqual(tiers, "default: balanced\n- fast: edits\n    effort claude=low, codex=low; model unset")
        self.assertNotIn("{'", tiers)
        rt = text.render("runtimes ls", {"runtimes": [{"name": "codex", "installed": False, "logged_in": None, "remedy": "install codex", "permission_modes": ["ask"]}]})
        self.assertEqual(rt, "codex  · not installed · logged in: unknown · permissions: ask\n  remedy: install codex")
        fw = text.render("framework describe", {"identity": "default@1.0.0", "source": "builtin", "extends": None,
                                                "roles": [{"name": "build", "kind": "lane", "summary": "Build", "ref": {"type": "text", "help": "issue"}, "flags": [{"name": "draft"}], "default_tier": "balanced", "weight": "heavy", "runtime": "codex", "requires_unattended": "no"}],
                                                "tiers": [], "settings": [{"key": "merge.mode", "type": "enum", "default": "auto", "description": "Merge", "enum": ["auto", "ask"], "minimum": None, "maximum": None, "value": "auto"}],
                                                "ticks": [], "warnings": []})
        self.assertIn("- build <issue> (lane, codex): Build\n    tier balanced; weight heavy; flags --draft", fw)
        self.assertIn("- merge.mode = auto [auto|ask]: Merge", fw)
        self.assertNotIn("minimum", fw)

    def test_host_set_plan_reads_as_sentences(self):
        out = text.render("host set", {"host": "local", "from": "ask", "to": "auto", "apply": "next-restart", "will_restart": ["demo"],
                                       "cleared": ["old"], "degraded": [{"unit": "demo", "fallback": "ask", "reason": "installed CLI does not support auto"}],
                                       "undo": ["airship", "host", "set", "local", "--permissions", "ask"]})
        self.assertEqual(out.splitlines()[0], "local: ask → auto (apply: next-restart)")
        self.assertIn("  degraded: demo → ask (installed CLI does not support auto)", out)
        self.assertIn("  cleared: old", out)
        self.assertIn("  undo: airship host set local --permissions ask", out)

    def test_help_listing_marks_non_agent_safe_rows(self):
        with tempfile.TemporaryDirectory() as home, mock.patch.dict(os.environ, {"AIRSHIP_HOME": home}):
            listing = text.render("help", main.dispatch(["help"]).data)
        rows = [line for line in listing.splitlines() if line.startswith("  init ")]
        self.assertEqual(len(rows), 1)
        self.assertTrue(rows[0].endswith("  *"), rows[0])
        self.assertTrue(any(line.startswith("  status ") and not line.endswith("*") for line in listing.splitlines()))
        self.assertTrue(listing.rstrip().endswith("* not agent_safe. `airship help <command>` for flags; `--json` for the catalog."))
        safe_only = text.render("commands", {"commands": [{"path": ["status"], "summary": "s", "group": "read", "agent_safe": True}]})
        self.assertNotIn("* not agent_safe", safe_only)

    def test_status_frames_render_tables_not_json(self):
        out = io.StringIO()
        frames = text.StatusFrames(out, clock=lambda: "12:00:00")
        frames({"type": "host_beat", "host": "local"})
        self.assertEqual(out.getvalue(), "")
        frames({"type": "host", "host": "local", "data": {"id": "local", "label": "local", "reachable": True, "capacity": {"used": 1, "slots": 2},
                                                           "units": [{"host": "local", "name": "demo", "role": "agent", "runtime": "claude", "activity": "working"}]}})
        frames({"type": "host_error", "host": "box-b", "error": {"message": "ssh failed"}})
        body = out.getvalue()
        self.assertIn("--- 12:00:00\nlocal (local) · asks first · 1/2 slots\nlocal  demo  agent  claude  working", body)
        self.assertIn("box-b: unreachable — ssh failed", body)
        self.assertNotIn('"schema"', body)

    def test_text_watch_goes_through_frames_in_main(self):
        with tempfile.TemporaryDirectory() as home, mock.patch.dict(os.environ, {"AIRSHIP_HOME": home}):
            captured = io.StringIO()
            def fake_watch(ctx, hosts, interval):
                ctx.emit({"type": "host", "host": "local", "data": {"id": "local", "label": "local", "reachable": True, "capacity": {"used": 0, "slots": 2}}})
                raise KeyboardInterrupt
            with mock.patch("airship.core.status.watch", side_effect=fake_watch), mock.patch("sys.stdout", captured):
                code = main.main(["status", "--watch"])
        self.assertEqual(code, 130)
        self.assertIn("local (local) · asks first · 0/2 slots", captured.getvalue())
        self.assertNotIn('"event"', captured.getvalue())


class TestGuideHygiene(unittest.TestCase):
    def test_guide_has_no_python_reprs_and_balanced_backticks(self):
        with tempfile.TemporaryDirectory() as home, mock.patch.dict(os.environ, {"AIRSHIP_HOME": home}):
            from airship import config
            from airship.framework import loader
            ctx = Ctx(cfg=config.Config(), host_id="local")
            ctx.set("caller", Caller())
            ctx.set("fw", loader.load(ctx.cfg))
            body = guide.render(ctx, "external")
        self.assertNotIn("{'", body)
        self.assertNotIn(" None", body)
        for line in body.splitlines():
            self.assertEqual(line.count("`") % 2, 0, line)
        self.assertIn("effort claude=", body)
        self.assertIn("models unset", body)
        self.assertIn("airship tour", body)
        self.assertIn("AIRSHIP_TEST=1", body)
        none = Ctx(cfg=config.Config(), host_id="local")
        none.set("caller", Caller())
        none.set("fw", Framework.none())
        self.assertNotIn("{'", guide.render(none, "orchestrator"))
