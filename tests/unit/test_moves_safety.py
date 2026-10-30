"""Pure preflight, dependency jobs, process safety, facts and evacuation tests."""
from __future__ import annotations

import argparse
from dataclasses import replace
import json
import os
from pathlib import Path
import threading
from unittest.mock import patch
import unittest

from airship import errors, paths, runtimes, store, util
from airship.core.activity import Poll
from airship.framework.model import Framework
from airship.host import procs
from airship.model import Activity, Capacity, Check, Observation, PaneRow, PaneView, Unit, verdict
from airship.moves import checks, deps, evacuate, facts, freeze, prompt, workspace
from airship.repo import checkout
from airship.runtimes.base import SessionRef
from tests.fakes.clock import FakeClock
from tests.fakes.procs import FakeProcs
from tests.fakes.runtime import FakeRuntime
from tests.unit.test_moves_workspace import WorkspaceFixture


class TestDeps(WorkspaceFixture):
    def track(self):
        self.g("add", ".")
        self.g("commit", "-qm", "dependency fixture")

    def test_every_lockfile_obeys_mirror_rule(self):
        for pattern, required, argv in deps.DETECTORS:
            name = pattern.replace("*", "")
            directory = pattern.split(".")[0].replace("*", "")
            self.write(directory + "/" + name, "lock")
        self.track()
        self.assertEqual(deps.detect(str(self.repo)), [])
        for pattern, required, argv in deps.DETECTORS:
            directory = pattern.split(".")[0].replace("*", "")
            dependency = self.repo / directory / required[0]
            if dependency.name == "pyvenv.cfg":
                dependency.parent.mkdir(parents=True, exist_ok=True)
                dependency.write_text("version = 3.12.0\n")
            else:
                dependency.mkdir(parents=True, exist_ok=True)
        jobs = deps.detect(str(self.repo))
        self.assertEqual(len(jobs), len(deps.DETECTORS))
        self.assertTrue(all(j["dir"] != "." for j in jobs))
        self.assertTrue(any("python3.12" in j.get("shell", "") for j in jobs))

    def test_yarn_berry_uv_workspace_and_flutter(self):
        self.write("web/yarn.lock", "__metadata:\n version: 1\n")
        self.write("api/uv.lock", "lock")
        self.write("api/pyproject.toml", "[tool.uv.workspace]\nmembers = []\n")
        self.write("mobile/pubspec.lock", "lock")
        self.write("mobile/pubspec.yaml", "dependencies:\n flutter:\n  sdk: flutter\n")
        self.track()
        for rel in ("web/.yarn", "api/.venv", "mobile/.dart_tool"):
            (self.repo / rel).mkdir(parents=True)
        (self.repo / "web/.yarn/install-state.gz").write_bytes(b"state")
        jobs = {j["id"]: j for j in deps.detect(str(self.repo))}
        self.assertIn("--immutable", jobs["web/yarn.lock"]["argv"])
        self.assertIn("--all-packages", jobs["api/uv.lock"]["argv"])
        self.assertEqual(jobs["mobile/pubspec.lock"]["argv"][0], "flutter")

    def test_framework_extend_replace_off_and_repo_precedence(self):
        self.write("pnpm-lock.yaml", "lock")
        self.track()
        (self.repo / "node_modules").mkdir()
        extra = [{"id": "framework", "dir": ".", "argv": ["true"]}]
        self.assertEqual(len(deps.plan(str(self.repo), extra)), 2)
        self.assertEqual(deps.plan(str(self.repo), extra, "replace"), extra)
        self.assertEqual(deps.plan(str(self.repo), extra, "off"), [])
        self.write(".airship/move.json", json.dumps({"rehydrate": [["true"]]}))
        self.track()
        self.assertEqual(deps.plan(str(self.repo), extra)[0]["id"], "repo-0")
        self.assertEqual(len(deps.plan(str(self.repo), extra)), 1)
        # An uncommitted config edit must never change the job.
        self.write(".airship/move.json", json.dumps({"rehydrate": [["false"]]}))
        self.assertEqual(deps.plan(str(self.repo), extra)[0]["argv"], ["true"])

    def test_trusted_base_executable_uses_shebang_and_skips_untrusted(self):
        script = self.write(".airship/rehydrate", "#!/usr/bin/env python3\nprint('completed')\n")
        script.chmod(0o755)
        self.track()
        self.assertEqual(deps.plan(str(self.repo), []), [])
        checkout.trust(str(self.repo))
        jobs = deps.plan(str(self.repo), [])
        self.assertEqual(jobs[0]["id"], "repo-rehydrate")
        self.write(".airship/rehydrate", "exit 1")
        results = deps.run(jobs, str(self.repo))
        self.assertTrue(results[0]["ok"])
        self.assertEqual(results[0]["last_line"], "completed")
        checkout.untrust(str(self.repo))
        with patch.object(util, "run") as runner, patch.object(checkout, "trusted", return_value=False):
            result = deps.run(jobs, str(self.repo))
        self.assertFalse(result[0]["ok"])
        self.assertIn("not trusted", result[0]["last_line"])
        runner.assert_not_called()

    def test_nonfatal_failure_login_shell_and_corepack_fallback(self):
        calls = []
        def run(argv, **kw):
            calls.append((argv, kw))
            return util.Proc(1, "", "missing pnpm") if "command -v" in argv[-1] else util.Proc(1, "", "install failed\nlast reason\n")
        with patch.object(util, "run", side_effect=run):
            results = deps.run([{"id": "web", "dir": ".", "argv": ["pnpm", "install", "--frozen-lockfile"]}], str(self.repo), timeout=3)
        self.assertFalse(results[0]["ok"])
        self.assertEqual(results[0]["last_line"], "last reason")
        self.assertTrue(any("corepack pnpm install --frozen-lockfile" in c[0][-1] for c in calls))
        self.assertEqual(calls[-1][1]["timeout"], 3)
        self.assertIn("-l", calls[-1][0])

    def test_internal_rehydrate_does_not_require_source_dep_dirs(self):
        self.write("package-lock.json", "lock")
        self.track()
        with patch.object(deps, "run", return_value=[]) as run:
            deps.cmd__rehydrate(self.ctx, argparse.Namespace(dir=str(self.repo)))
        self.assertEqual(run.call_args.args[0][0]["argv"], ["npm", "ci"])

    def test_direnv_allow_content_mirrored_and_toolchain_runs_first(self):
        self.write("mise.toml", "[tools]\n")
        envrc = self.write(".envrc", "export EXAMPLE=1\n")
        status = json.dumps({"loadedRC": {"path": str(envrc), "allowed": 0}})
        with patch("airship.moves.deps.shutil.which", return_value="/fake/direnv"), patch.object(util, "run", return_value=util.Proc(0, status, "")):
            jobs = deps._host_jobs(str(self.repo), [{"id": "install", "dir": ".", "argv": ["true"]}])
        self.assertEqual([j["id"] for j in jobs[:2]], ["toolchain", "direnv-allow"])
        self.assertTrue(jobs[-1]["direnv"])
        commands = []
        with patch.object(util, "run", side_effect=lambda argv, **kw: (commands.append(argv[-1]) or util.Proc(0, "", ""))):
            self.assertTrue(all(r["ok"] for r in deps.run(jobs, str(self.repo))))
        self.assertLess(commands.index("mise install"), commands.index("direnv allow"))
        self.assertTrue(any("direnv exec" in c for c in commands))
        envrc.write_text("changed")
        with patch.object(util, "run", return_value=util.Proc(0, "", "")):
            results = deps.run(jobs, str(self.repo))
        self.assertFalse(next(r for r in results if r["id"] == "direnv-allow")["ok"])

    def test_dependency_jobs_run_two_at_a_time(self):
        lock, barrier = threading.Lock(), threading.Barrier(2)
        active, maximum = 0, 0
        def runner(argv, **kw):
            nonlocal active, maximum
            with lock:
                active += 1
                maximum = max(active, maximum)
            barrier.wait(timeout=3)
            with lock:
                active -= 1
            return util.Proc(0, "", "")
        jobs = [{"id": str(n), "dir": ".", "argv": ["true"]} for n in range(4)]
        with patch.object(util, "run", side_effect=runner):
            self.assertTrue(all(r["ok"] for r in deps.run(jobs, str(self.repo))))
        self.assertEqual(maximum, 2)


class TestFreeze(WorkspaceFixture):
    def setUp(self):
        super().setUp()
        self.fake = FakeProcs()
        self.fake.add(810001, 1, "fake-agent", uid=os.getuid(), cwd=str(self.repo))
        self.fake.add(810002, 810001, "pytest -x", uid=os.getuid(), ports=[8080])
        self.fake.add(810003, 1, "node server.js", uid=os.getuid(), cwd=str(self.repo / "web"))
        self.fake.add(810004, 1, "node other.js", uid=os.getuid(), cwd=str(self.base / "unrelated"))
        self.unit.update(pid=810001)

    def test_owned_strays_and_unowned_checkout_are_distinct(self):
        with self.fake.installed():
            sole = freeze.classify(self.fake.proc_table(), self.unit)
            owned = freeze.classify(self.fake.proc_table(), {**self.unit, "owns_worktree": True})
        self.assertEqual(sole["strays"], [])
        self.assertEqual(sole["unowned_strays"], [810003])
        self.assertEqual(owned["strays"], [810003])
        self.assertEqual(owned["children"], [810002])

    def test_every_irreversible_pattern_and_now_hard_waits(self):
        commands = ["git push", "forge pr merge", "npm publish", "twine upload", "docker push", "terraform apply", "pulumi up", "kubectl delete", "helm upgrade"]
        for n, command in enumerate(commands):
            with self.subTest(command=command):
                row = {"pid": 810100 + n, "ppid": 810001, "pgid": 810100 + n, "uid": os.getuid(), "args": command}
                with self.fake.installed():
                    classified = freeze.classify(self.fake.proc_table() + [row], self.unit)
                self.assertTrue(classified["irreversible"])
                result = checks.run_source({"unit": {"exists": True, "alive": True}, "shared": classified}, {"when": "now"})
                self.assertEqual(next(c for c in result if c.id == "shared.hard_wait").level, "wait")

    def test_agent_prompt_mentioning_git_is_not_an_operation(self):
        rt = FakeRuntime()
        runtimes.register("fake", lambda: rt)
        self.addCleanup(lambda: runtimes.unregister("fake"))
        self.fake.add(810000, 1, "/bin/sh launch.sh", uid=os.getuid(), cwd=str(self.repo))
        self.fake.procs[810001]["ppid"] = 810000
        self.fake.procs[810001]["args"] = "fake-agent -- Orient from git status, then git push when done"
        self.fake.add(810006, 810001, "git push origin main", uid=os.getuid())
        unit = {**self.unit, "pid": 810000, "runtime": "fake"}
        with self.fake.installed():
            classified = freeze.classify(self.fake.proc_table(), unit)
        self.assertEqual(classified["hard_wait"], ["git push origin main"])
        self.assertEqual([p["pid"] for p in classified["irreversible"]], [810006])

    def test_transcript_readers_are_not_holders(self):
        from airship.runtimes import base
        self.fake.add(810007, 1, "airship transcript worker --follow", uid=os.getuid(), reads=["/w/session.jsonl"])
        self.fake.add(810008, 1, "other-writer", uid=os.getuid(), files=["/w/session.jsonl"])
        with self.fake.installed():
            self.assertEqual(base._holders(["/w/session.jsonl"]), [810008])
            self.assertEqual(sorted(base._holders(["/w/session.jsonl"], writable=False)), [810007, 810008])

    def test_declared_pid_regex_command_and_untrusted_skip(self):
        pidfile = self.write("lock.pid", "810002")
        decls = [{"label": "lock", "pidfile": str(pidfile), "status": "wait"},
                 {"label": "tests", "argv": r"pytest\s+-x", "status": "fail"},
                 {"label": "migration", "command": "printf 'migration active'; exit 1", "status": "fail"}]
        with self.fake.installed():
            self.assertEqual(len(freeze.blockers(self.unit, decls)), 2)
            checkout.trust(str(self.repo))
            result = freeze.blockers(self.unit, decls)
        self.assertEqual(len(result), 3)
        self.assertEqual(result[-1]["reason"], "migration active")

    def test_ports_kill_confirmation_and_driver_exclusion(self):
        self.fake.add(os.getpid(), 1, "driver", uid=os.getuid())
        self.fake.unkillable.add(810002)
        with self.fake.installed():
            self.assertEqual(freeze.ports([810001, 810002]), [8080])
            survivors = freeze.kill_and_confirm([810001, 810002, os.getpid()], grace=0)
        self.assertEqual(survivors, sorted([810002, os.getpid()]))
        self.assertNotIn(os.getpid(), self.fake.killed)
        self.assertIn(810001, self.fake.killed)

    def test_containers_use_labels_and_bind_mounts_never_kill(self):
        prefix = ".".join(("com", "docker", "compose", "project"))
        rows = [{"Id": "owned", "Name": "/web", "Config": {"Labels": {prefix: "app", prefix + ".working_dir": str(self.repo)}}, "Mounts": []},
                {"Id": "unrelated", "Config": {"Labels": {}}, "Mounts": []}]
        with patch.object(util, "run", side_effect=[util.Proc(0, "owned\nunrelated\n", ""), util.Proc(0, json.dumps(rows), "")]):
            result = freeze.containers(self.unit)
        self.assertEqual([c["id"] for c in result], ["owned"])

    def test_adopted_runtime_tree_keeps_shell_and_shared_stack_waits(self):
        rt = FakeRuntime()
        runtimes.register("fake", lambda: rt)
        self.addCleanup(lambda: runtimes.unregister("fake"))
        self.fake.add(810000, 1, "zsh", uid=os.getuid(), cwd=str(self.repo))
        self.fake.procs[810001]["ppid"] = 810000
        self.fake.add(810005, 810001, "docker compose -p shared up", uid=os.getuid())
        unit = {**self.unit, "pid": 810000, "pane_pid": 810000, "in_place": True, "runtime": "fake", "owns_worktree": True}
        with self.fake.installed():
            classified = freeze.classify(self.fake.proc_table(), unit)
        self.assertEqual(classified["agent"], [810001])
        self.assertNotIn(810000, classified["children"] + classified["strays"])
        prefix = ".".join(("com", "docker", "compose", "project"))
        rows = [{"Config": {"Labels": {prefix: "shared", prefix + ".working_dir": str(self.base / "shared")}}}]
        with self.fake.installed(), patch.object(freeze, "_docker_rows", return_value=rows):
            self.assertTrue(freeze._shared_stack(unit, self.fake.proc_table()))


class TestChecks(unittest.TestCase):
    def source(self, **kwargs):
        return {"unit": {"exists": True, "alive": True}, "session": {"id": "s", "strategy": "resume"}, **kwargs}

    def levels(self, checks_):
        return {c.id: c.level for c in checks_}

    def test_source_catalogue_failure_and_wait_table(self):
        cases = [("unit.on_move", "unit", "on_move", "refuse", "fail"),
                 ("unit.not_moving", "unit", "moving", {"id": "m"}, "fail"),
                 ("session.exclusive", "session", "exclusive", "other writer", "fail"),
                 ("git.op_in_progress", "git", "op_in_progress", ["merge"], "fail"),
                 ("git.conflicts", "git", "conflicts", ["f"], "fail"),
                 ("git.index_lock", "git", "index_lock", True, "wait"),
                 ("git.submodule_dirty", "git", "submodule_dirty", ["vendor/x"], "fail"),
                 ("ws.nested_repo", "ws", "nested_repo", ["nested"], "fail"),
                 ("ws.carry_size", "ws", "carry_mb", 501, "fail"),
                 ("shared.idle", "shared", "idle", False, "wait"),
                 ("shared.blockers", "shared", "blockers", [{"reason": "running"}], "fail")]
        for id_, area, key, value, expected in cases:
            facts_ = self.source()
            facts_.setdefault(area, {})[key] = value
            with self.subTest(id=id_):
                result = checks.run_source(facts_, {})
                self.assertEqual(self.levels(result)[id_], expected)
                self.assertTrue(next(c for c in result if c.id == id_).remedy or id_ == "shared.idle")

    def test_every_catalogue_id_is_emitted(self):
        rows = checks.run_source(self.source(), {}) + checks.run_dest({"dest": {}, "session": {}}, {})
        self.assertEqual(set(checks.CHECKS) - {c.id for c in rows}, set())

    def test_dest_table_and_permission_remedy_operator_only(self):
        cases = [("dest.reachable", "reachable", False), ("dest.same_host", "same_host", True),
                 ("dest.capacity", "capacity_reason", "no slots"), ("dest.memory", "memory", 1),
                 ("dest.disk", "disk", 0), ("dest.name", "name_taken", True), ("dest.path", "path_taken", True)]
        for id_, key, value in cases:
            with self.subTest(id=id_):
                self.assertEqual(self.levels(checks.run_dest({"dest": {key: value}}, {}))[id_], "fail")
        result = checks.run_dest({"host": "box-b", "dest": {"source_permissions": "unattended", "permissions": "ask"}}, {})
        permissions = next(c for c in result if c.id == "dest.permissions")
        self.assertEqual(permissions.level, "warn")
        self.assertTrue(permissions.operator_only)
        self.assertEqual(permissions.command[-1], "unattended box-b")
        self.assertEqual(self.levels(checks.run_dest({"dest": {"permissions": "ask", "requires_unattended": "required"}}, {}))["dest.permissions"], "fail")

    def test_leave_strict_framework_crash_and_verdict(self):
        facts_ = self.source(git={"submodule_dirty": ["vendor/x"], "conflicts": ["f"]}, framework_error="hook failed")
        original = checks.run_source(facts_, {})
        changed = checks.apply_leave(original, ["git.submodule_dirty", "git.conflicts", "framework.preflight"])
        levels = self.levels(changed)
        self.assertEqual(levels["git.submodule_dirty"], "warn")
        self.assertEqual(levels["git.conflicts"], "fail")
        self.assertEqual(levels["framework.preflight"], "warn")
        self.assertEqual(self.levels(original)["framework.preflight"], "fail")
        strict = checks.apply_leave(changed, [], strict=True)
        self.assertEqual(self.levels(strict)["git.submodule_dirty"], "fail")
        self.assertEqual(verdict(changed), "fail")
        self.assertEqual(verdict([Check("a", "warn", "a"), Check("b", "wait", "b")]), "wait")

    def test_version_cli_ctx_model_and_case_collisions(self):
        facts_ = {"dest": {"source_version": "1.0", "version": "2.0", "case_insensitive": True,
                           "case_collisions": [["a", "A"]]},
                  "session": {"dest_cli": {"installed": True, "logged_in": False},
                              "ctx_limit": {"invalid": True}, "model": {"missing": True}}}
        levels = self.levels(checks.run_dest(facts_, {}))
        for key in ("dest.version", "session.dest_cli", "session.ctx_limit", "ws.case_collision"):
            self.assertEqual(levels[key], "fail")
        self.assertEqual(levels["session.model"], "warn")

    def test_render_has_remedies_and_failed_first(self):
        report = {"unit": "worker", "from": "box-a", "to": "box-b", "checks": [
            Check("a", "warn", "warning", remedy="try later"), Check("b", "fail", "failure", remedy="fix it")],
            "plan": {"workspace": {"lands_at": "worktrees/app/worker"}, "deps": ["npm ci"]}}
        text = checks.render(report)
        self.assertLess(text.index("failure"), text.index("warning"))
        self.assertIn("fix: fix it", text)
        self.assertIn("Not moved: 1 checks failed", text)


class TestPrompt(unittest.TestCase):
    def test_path_map_boundaries_longest_match_and_no_double_mapping(self):
        mapping = {"/data/you": "/data/bob", "/data/you/app": "/data/bob/work"}
        self.assertEqual(prompt.map_path("/data/you/app/f", mapping), "/data/bob/work/f")
        self.assertEqual(prompt.map_path("/data/younger/f", mapping), "/data/younger/f")
        self.assertEqual(prompt.map_path("cmd '/data/you/app/f' /data/you/data", mapping), "cmd '/data/bob/work/f' /data/bob/data")
        self.assertEqual(prompt.map_path("/a/f", {"/a": "/b", "/b": "/c"}), "/b/f")

    def test_prompt_optional_lines_and_rollback(self):
        rec = {"from": "box-a", "to": "box-b", "when": "now", "last_step": "tests passed",
               "branch": "airship/worker/fix", "path_map": {"/old": "/new"}, "note": "operator note",
               "spec": {"caps": {"inbox": True}},
               "rehydrate": [{"id": "npm", "cmd": "npm ci", "ok": False, "last_line": "failed"}]}
        manifest = {"workspace": {"mode": "git-owned", "branch": "fix", "head": "a" * 40,
                                  "identity": {"upstream_remote": "upstream"}, "left_behind": [{"path": "large"}]}}
        text = prompt.resume_prompt(rec, manifest, {"resume_note": "framework note"})
        for sentence in ("interrupted mid-step", "staged, unstaged", "Paths changed", "git push upstream", "npm ci", "large", "open decisions", "operator note", "framework note"):
            self.assertIn(sentence, text)
        self.assertNotIn("Paths changed", prompt.resume_prompt({"from": "a", "to": "b", "path_map": {"/same": "/same"}}, manifest, {}))
        self.assertIn("still on box-a", prompt.rollback_prompt({**rec, "failed_phase": "verify", "error": "login", "hint": "log in first"}))


class TestFacts(WorkspaceFixture):
    def setUp(self):
        super().setUp()
        self.runtime = FakeRuntime()
        runtimes.register("fake", lambda: self.runtime)
        self.addCleanup(lambda: runtimes.unregister("fake"))
        self.ctx.set("fw", Framework.none())

    def test_destination_facts_policy_model_ports_case_and_have(self):
        self.ctx.cfg.raw["models"] = {"fake": {"agent": {"model": "stub-small"}}}
        source = {"version": "1.0.0", "from_env": {"home": "/home/you"},
                  "session": {"id": "s", "files": ["opaque"]},
                  "ws": {"root": str(self.repo), "identity": __import__("airship.repo.identity", fromlist=["identity"]).identity(str(self.repo)), "carry_mb": 2, "deps": []},
                  "shared": {"ports": []}}
        spec = {"name": "worker", "host": "box-a", "role": "agent", "runtime": "fake", "repo": source["ws"]["identity"],
                "permission": "unattended", "model": "stub-large", "model_source": "default"}
        with patch.object(facts.placement, "capacity", return_value=Capacity(mem_free_pct=50, disk_free_gb=50)), patch.object(facts.platform, "disk_free_gb", return_value=50), patch.object(facts.platform, "case_insensitive", return_value=False), patch.object(facts, "_tools", return_value={}):
            result = facts.dest_facts(self.ctx, spec, {"source_facts": source})
        self.assertEqual(result["dest"]["permissions"], "ask")
        self.assertEqual(result["session"]["strategy"], "resume")
        self.assertEqual(result["session"]["model"]["value"], "stub-small")
        self.assertTrue(result["session"]["model"]["changed"])
        self.assertIn("workspace", result["plan"])
        self.assertEqual(result["dest"]["disk_required"], 5.006)

    def test_source_fact_collection_with_fake_poll_never_touches_tmux(self):
        store.write_json(paths.unit_state("worker"), {"name": "worker", "cwd": str(self.repo), "session_id": "s"})
        u = Unit(name="worker", host="local", runtime="fake", session_id="s", dir=str(self.repo), pane_id="%1", socket="fake", pane_pid=810001)
        row = PaneRow(server="airship", socket="fake", session="worker", window=0, pane_id="%1", pane_pid=810001, cwd=str(self.repo))
        own = {"pid": 810001, "ppid": 1, "args": "fake-agent", "uid": -1}
        unrelated = {"pid": 810002, "ppid": 1, "args": "unrelated-process-data", "uid": -1}
        poll = Poll(procs=[own, unrelated], rows=[row])
        poll._views[("fake", "%1")] = PaneView(row=row)
        self.ctx._airship_poll = poll
        with patch.object(facts.units, "find", return_value=u), patch.object(facts, "unit_activity", return_value=(Activity("idle"), Observation("idle"))), patch.object(facts.freeze, "containers", return_value=[]), patch.object(facts.freeze, "ports", return_value=[]):
            result = facts.source_facts(self.ctx, "worker", {})
        self.assertTrue(result["unit"]["alive"])
        self.assertEqual(result["ws"]["mode"], "git-sole")
        self.assertEqual(result["session"]["id"], "s")
        self.assertEqual(result["shared"]["hard_wait"], [])
        self.assertEqual(result["spec"]["procs"], [own])
        self.assertNotIn("unrelated-process-data", json.dumps(result))

    def test_have_tips_includes_unpushed_and_bounded(self):
        checkout.register(str(self.repo))
        ident = __import__("airship.repo.identity", fromlist=["identity"]).identity(str(self.repo))
        result = facts.have_tips(self.ctx, ident)
        self.assertIn(self.g("rev-parse", "HEAD"), result)
        self.assertLessEqual(len(result), 200)

    def test_tool_cache_and_fresh(self):
        with patch.object(util, "run", return_value=util.Proc(0, "/fake/tool\n", "")) as run:
            first = facts._tools(["fake-tool"])
            self.assertEqual(facts._tools(["fake-tool"]), first)
            self.assertEqual(run.call_count, 1)
            facts._tools(["fake-tool"], fresh=True)
            self.assertEqual(run.call_count, 2)

    def test_destination_own_reservation_is_not_counted_twice(self):
        store.write_json(paths.state_dir() / "reservations.json", [{"move_id": "mv", "weight": "heavy", "expires": util.now() + 100}])
        cap = Capacity(slots=1, reserved=1, heavy_slots=1, heavy_used=1, mem_free_pct=50, disk_free_gb=50)
        with patch.object(facts.placement, "capacity", side_effect=lambda *a: replace(cap)), patch.object(facts.platform, "disk_free_gb", return_value=50), patch.object(facts.platform, "case_insensitive", return_value=False), patch.object(facts, "_tools", return_value={}):
            before = facts.dest_facts(self.ctx, {"name": "worker", "role": "agent", "weight": "heavy"}, {})
            during = facts.dest_facts(self.ctx, {"name": "worker", "role": "agent", "weight": "heavy"}, {"move_id": "mv"})
        self.assertTrue(before["dest"]["capacity_reason"])
        self.assertFalse(during["dest"]["capacity_reason"])

    def test_framework_failure_is_leavable_and_busy_probe_is_hard_wait(self):
        self.ctx.fw.move.preflight = {"exec": "check.py"}
        data = {"spec": {}, "shared": {"hard_wait": []}}
        with patch.object(facts.fw_exec, "call", side_effect=errors.AirshipError("framework", "hook failed", code="framework_hook_failed")):
            facts._framework_facts(self.ctx, data, "src", str(self.repo), [])
        self.assertEqual(data["framework_error"], "hook failed")
        row = next(c for c in checks.run_source(data, {}) if c.id == "framework.preflight")
        self.assertTrue(row.leavable)
        self.ctx.fw.move.preflight = None
        self.ctx.fw.refresh.busy_probe = {"exec": "busy.py"}
        with patch.object(facts.fw_exec, "call", return_value={"busy": True, "reason": "transaction active"}):
            facts._framework_facts(self.ctx, data, "src", str(self.repo), [])
        self.assertIn("transaction active", data["shared"]["hard_wait"])

    def test_context_limit_invalid_and_explicit_model_is_kept(self):
        source = {"session": {"id": "s"}, "ws": {"pins": {".node-version": "18"}}}
        spec = {"name": "worker", "role": "agent", "runtime": "fake", "model": "unlisted", "model_source": "explicit", "ctx_limit": 1, "ctx_limit_source": "explicit"}
        with patch.object(facts.placement, "capacity", return_value=Capacity(mem_free_pct=50, disk_free_gb=50)), patch.object(facts.platform, "disk_free_gb", return_value=50), patch.object(facts.platform, "case_insensitive", return_value=False), patch.object(facts, "_tools", return_value={}), patch.object(util, "run", return_value=util.Proc(0, "v20.0.0", "")):
            result = facts.dest_facts(self.ctx, spec, {"source_facts": source})
        self.assertEqual(result["session"]["model"]["value"], "unlisted")
        self.assertTrue(result["session"]["model"]["missing"])
        self.assertTrue(result["session"]["ctx_limit"]["invalid"])
        self.assertTrue(result["dest"]["toolchain"])


class TestEvacuate(WorkspaceFixture):
    def setUp(self):
        super().setUp()
        self.ctx.cfg.raw = {"self": "box-a", "hosts": {"box-a": {}, "box-b": {"tags": ["docker"]}, "box-c": {}, "box-d": {"evacuate_target": False}}}
        self.ctx.set("host_id", "box-a")

    def options(self):
        units = [{"name": "heavy", "host": "box-a", "role": "agent", "weight": "heavy", "containers": [{}]},
                 {"name": "light", "host": "box-a", "role": "agent", "weight": "light"},
                 {"name": "planner", "host": "box-a", "role": "orchestrator"}]
        caps = {h: Capacity(slots=1, heavy_slots=1, mem_free_pct=50, disk_free_gb=50, tags=["docker"] if h == "box-b" else []) for h in ("box-b", "box-c", "box-d")}
        reports = {u["name"]: {h: {"verdict": "ok"} for h in caps} for u in units}
        return {"units": units, "capacities": caps, "reports": reports}

    def test_heavy_first_capacity_reserved_docker_and_exclusions(self):
        options = self.options()
        result = evacuate.plan(self.ctx, "box-a", options)
        self.assertEqual([p["unit"] for p in result], ["box-a:heavy", "box-a:light"])
        self.assertEqual([p["to"] for p in result], ["box-b", "box-c"])
        self.assertEqual(options["capacities"]["box-b"].used, 0)
        options["include_orchestrators"] = True
        result = evacuate.plan(self.ctx, "box-a", options)
        self.assertIsNone(result[-1]["to"])

    def test_only_filters_failing_host_and_unhealthy(self):
        options = self.options()
        options.update(only="light", to="box-b")
        options["reports"]["light"]["box-b"] = {"verdict": "fail", "headline": "not logged in"}
        result = evacuate.plan(self.ctx, "box-a", options)
        self.assertEqual(len(result), 1)
        self.assertIsNone(result[0]["to"])
        self.assertEqual(result[0]["reason"], "not logged in")

    def test_results_rollup_and_parallel_errors(self):
        planned = [{"unit": "box-a:a", "to": "box-b", "reason": ""}, {"unit": "box-a:b", "to": None, "reason": "full"}]
        with patch.object(evacuate.driver, "cmd_move", return_value={"outcome": "moved", "move_id": "mv"}):
            result = evacuate.run(self.ctx, planned, {})
        self.assertEqual([r["exit"] for r in result], [0, 3])
        self.assertEqual(evacuate.rollup(result), 8)
        self.assertEqual(evacuate.rollup([]), 0)
        self.assertEqual(evacuate.rollup([{"exit": 11}, {"exit": 12}]), 11)
        self.assertEqual(evacuate.rollup([{"exit": 12}, {"exit": 8}]), 12)
        with patch.object(evacuate.driver, "cmd_move", side_effect=errors.AirshipError("frozen", "unreachable")):
            result = evacuate.run(self.ctx, planned[:1], {})
        self.assertEqual(result[0]["exit"], 11)

    def test_explicit_target_overrides_automatic_evacuation_exclusion(self):
        options = self.options()
        options.update(only="light", to="box-d")
        self.assertEqual(evacuate.plan(self.ctx, "box-a", options)[0]["to"], "box-d")

    def test_parallel_limit_and_invalid_zero(self):
        barrier, lock = threading.Barrier(2), threading.Lock()
        active, maximum = 0, 0
        def move(*args):
            nonlocal active, maximum
            with lock:
                active += 1
                maximum = max(maximum, active)
            barrier.wait(timeout=3)
            with lock:
                active -= 1
            return {"outcome": "moved", "move_id": "mv"}
        planned = [{"unit": "box-a:" + str(n), "to": "box-b", "reason": ""} for n in range(4)]
        with patch.object(evacuate.driver, "cmd_move", side_effect=move):
            self.assertTrue(all(r["exit"] == 0 for r in evacuate.run(self.ctx, planned, {"parallel": 2})))
        self.assertEqual(maximum, 2)
        with self.assertRaises(errors.AirshipError):
            evacuate.run(self.ctx, planned, {"parallel": 0})


if __name__ == "__main__":
    unittest.main()
