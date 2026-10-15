"""Recovery, policy and arbitrary-repo regressions with isolated files and fake panes."""
import contextlib
import io
import json
import os
from pathlib import Path
from types import SimpleNamespace
import unittest
from unittest import mock

from airship import errors, paths, store, util
from airship.core import state
from airship.model import Activity, Blocked, Capacity, Observation, PaneRow, PaneView, Unit
from airship.moves import api, checks, deps, driver, facts, freeze, gc, hostops, records, stream, workspace
from airship.repo import worktree
from tests.unit import test_moves_hostops as host_fixture
from tests.unit import test_moves_stream as stream_fixture
from tests.unit.test_moves_workspace import WorkspaceFixture

MID = host_fixture.MID


class TestWorkspaceRecovery(WorkspaceFixture):
    def test_resume_after_both_patches_before_untracked_files(self):
        self.write("same.txt", "staged\n")
        self.g("add", "same.txt")
        self.write("same.txt", "unstaged\n")
        self.write("fresh", "untracked")
        manifest = self.snap()
        os.environ["AIRSHIP_HOME"] = str(self.base / "state-d")
        dest = {"id": MID, "name": "worker"}
        with mock.patch.object(workspace.carry, "extract_tar", side_effect=RuntimeError("crash")):
            with self.assertRaises(RuntimeError):
                workspace.land(self.ctx, manifest, str(self.bundle), dest)
        landed = workspace.land(self.ctx, manifest, str(self.bundle), dest)
        self.assertEqual(workspace.verify(manifest, landed["cwd"]), [])
        self.assertEqual(self.g("show", ":same.txt", cwd=landed["root"]), "staged")
        self.assertEqual((Path(landed["root"]) / "same.txt").read_text(), "unstaged\n")
        self.assertEqual((Path(landed["root"]) / "fresh").read_text(), "untracked")

    def test_new_empty_directory_prevents_source_deletion(self):
        source, _ = worktree.prepare(self.ctx, "worktree", {"cwd": str(self.repo), "name": "worker"})
        before = worktree._digest(source)
        (Path(source) / "new-work").mkdir()
        self.assertFalse(worktree.remove_if_unchanged(source, before))
        self.assertTrue((Path(source) / "new-work").exists())

    def test_directory_mode_change_prevents_source_deletion(self):
        source, _ = worktree.prepare(self.ctx, "worktree", {"cwd": str(self.repo), "name": "worker"})
        directory = Path(source) / "private"
        directory.mkdir(mode=0o755)
        before = worktree._digest(source)
        directory.chmod(0o700)
        self.assertFalse(worktree.remove_if_unchanged(source, before))

    def test_new_fifo_prevents_cleanup_without_opening_it(self):
        source, _ = worktree.prepare(self.ctx, "worktree", {"cwd": str(self.repo), "name": "worker"})
        before = worktree._digest(source)
        os.mkfifo(Path(source) / "pipe")
        self.assertFalse(worktree.remove_if_unchanged(source, before))
        self.assertTrue((Path(source) / "pipe").exists())

    def test_directory_creation_is_journaled_before_mkdir(self):
        folder = self.userhome / "notes"
        folder.mkdir()
        (folder / "file").write_text("notes")
        self.unit["cwd"] = str(folder)
        manifest = self.snap()
        os.environ["AIRSHIP_HOME"] = str(self.base / "state-d")
        class Ledger(list):
            def append(inner, item):
                self.assertFalse(Path(item["path"]).exists())
                super(Ledger, inner).append(item)
                raise RuntimeError("crash after journal")
        dest = {"name": "worker", "created": Ledger()}
        with self.assertRaises(RuntimeError):
            workspace.land(self.ctx, manifest, str(self.bundle), dest)
        landed = workspace.land(self.ctx, manifest, str(self.bundle), dest)
        self.assertEqual((Path(landed["root"]) / "file").read_text(), "notes")

    def test_non_git_dependency_plan_is_carried(self):
        folder = self.userhome / "notes"
        folder.mkdir()
        (folder / "package-lock.json").write_text("{}")
        (folder / "node_modules").mkdir()
        self.unit["cwd"] = str(folder)
        manifest = self.snap()
        self.assertEqual(manifest["deps"][0]["argv"], ["npm", "ci"])
        self.assertNotIn("node_modules", manifest["workspace"]["digests"])

    def test_invalid_worktree_unit_name_cannot_escape_home(self):
        with self.assertRaises(errors.AirshipError):
            worktree.prepare(self.ctx, "worktree", {"cwd": str(self.repo), "name": "../../escape"})

    def test_dependency_backup_lock_is_not_an_install_job(self):
        self.write("bun.lock.old", "backup")
        self.g("add", "bun.lock.old")
        self.g("commit", "-qm", "backup fixture")
        (self.repo / "node_modules").mkdir()
        self.assertEqual(deps.detect(str(self.repo)), [])

    def test_invalid_repo_configuration_raises_airship_error(self):
        for cfg in ({"carry": 42}, {"skip": [False]}, {"blockers": ["bad"]}, {"max_carry_mb": "large"}):
            with self.subTest(cfg=cfg):
                self.write(".airship/move.json", json.dumps(cfg))
                self.g("add", ".airship/move.json")
                self.g("commit", "-qm", "configuration fixture")
                with self.assertRaises(errors.AirshipError) as exc:
                    deps._repo_config(str(self.repo))
                self.assertEqual(exc.exception.code, "preflight_failed")

    def test_invalid_blocker_regex_is_refused_without_waiting(self):
        for key in ("argv", "compose_project"):
            with self.subTest(key=key), self.assertRaises(errors.AirshipError) as exc:
                freeze.blockers({"procs": []}, [{key: "["}])
            self.assertEqual(exc.exception.code, "preflight_failed")

    def test_dependency_probe_failure_is_local_to_one_job(self):
        def run(argv, **kw):
            if "command -v" in argv[-1]:
                raise OSError("probe failed")
            return util.Proc(0, "installed", "")
        with mock.patch.object(util, "run", side_effect=run):
            result = deps.run([{"id": "web", "argv": ["pnpm", "install"]},
                               {"id": "other", "argv": ["true"]}], str(self.repo))
        self.assertFalse(result[0]["ok"])
        self.assertIn("probe failed", result[0]["last_line"])
        self.assertTrue(result[1]["ok"])

    def test_script_tempfile_removed_after_early_dependency_refusal(self):
        made = []
        original = deps.tempfile.NamedTemporaryFile
        def temporary(*args, **kwargs):
            fh = original(*args, **kwargs)
            made.append(Path(fh.name))
            return fh
        with mock.patch.object(deps.tempfile, "NamedTemporaryFile", side_effect=temporary):
            result = deps.run([{"id": "script", "script": "#!/bin/sh\ntrue\n", "envrc_sha256": "missing"}], str(self.repo))
        self.assertFalse(result[0]["ok"])
        self.assertEqual(len(made), 1)
        self.assertFalse(made[0].exists())

    def source_facts(self):
        state.update("worker", role="orchestrator", runtime="fake", cwd=str(self.repo))
        u = Unit(name="worker", host="local", runtime="fake", dir=str(self.repo), pane_id="%1", socket="fake")
        row = PaneRow(server="airship", socket="fake", session="worker", window=0, pane_id="%1", cwd=str(self.repo))
        poll = SimpleNamespace(procs=[], rows=lambda: [row], view=lambda r: PaneView(row=r, procs=[], capture=lambda *a: "> "))
        self.ctx._airship_poll = poll
        with contextlib.ExitStack() as stack:
            stack.enter_context(mock.patch.object(facts.units, "find", return_value=u))
            stack.enter_context(mock.patch.object(facts, "unit_activity", return_value=(Activity("idle"), Observation())))
            stack.enter_context(mock.patch.object(facts.freeze, "classify", return_value={"strays": [], "unowned_strays": [], "hard_wait": [], "children": []}))
            stack.enter_context(mock.patch.object(facts.freeze, "containers", return_value=[]))
            stack.enter_context(mock.patch.object(facts.freeze, "ports", return_value=[]))
            from tests.fakes.runtime import FakeRuntime
            stack.enter_context(mock.patch.object(facts.runtimes, "get", return_value=FakeRuntime()))
            return facts.source_facts(self.ctx, "worker", {})

    def test_orchestrator_decision_count_excludes_delivered_answers(self):
        for n, status, delivered in ((1, "open", False), (2, "answered", False), (3, "answered", True)):
            did = f"d-{n:012x}"
            store.write_json(paths.decision_file(did), {"id": did, "host": "local", "asker": {"kind": "unit", "unit": "worker"},
                             "status": status, "delivered": delivered})
        result = self.source_facts()
        self.assertEqual(len(result["decisions"]), 2)
        self.assertEqual(driver._plan(result, {}, result["spec"], {})["decisions"], 2)

    def test_staged_submodule_is_refused_in_preflight(self):
        self.g("update-index", "--add", "--cacheinfo", "160000," + self.g("rev-parse", "HEAD") + ",nested")
        result = self.source_facts()
        rows = {c.id: c for c in checks.run_source(result, {})}
        self.assertEqual(rows["git.submodule_dirty"].level, "fail")

    def test_unborn_repo_is_refused_in_preflight(self):
        self.repo = self.userhome / "empty-repo"
        self.repo.mkdir()
        self.g("init", "-q", "-b", "trunk")
        result = self.source_facts()
        row = next(c for c in checks.run_source(result, {}) if c.id == "ws.mode")
        self.assertEqual(row.level, "fail")
        self.assertIn("first", row.remedy)

    def test_control_storage_inside_workspace_is_refused_before_snapshot(self):
        os.environ["AIRSHIP_HOME"] = str(self.repo / "control")
        result = self.source_facts()
        row = next(c for c in checks.run_source(result, {}) if c.id == "ws.mode")
        self.assertEqual(row.level, "fail")
        self.assertIn("AIRSHIP_HOME", row.remedy)
        with self.assertRaises(errors.AirshipError):
            self.snap()
        self.assertFalse(self.bundle.exists())

    def test_clean_tracked_paths_are_checked_for_case_collisions(self):
        original = facts.z
        def files(root, *args):
            if args == ("ls-files", "-z"):
                return ["Web/a", "web/b"]
            return original(root, *args)
        with mock.patch.object(facts, "z", side_effect=files):
            result = self.source_facts()
        self.assertIn(["Web", "web"], result["ws"]["case_collisions"])

    def test_preflight_path_map_survives_driver_plan(self):
        mapping = {str(self.userhome): str(self.base / "dest"), str(self.repo): str(self.base / "dest/worktree")}
        result = driver._plan({}, {"plan": {"workspace": {"path_map": mapping}}}, {}, {})
        self.assertEqual(result["workspace"]["path_map"], mapping)

    def test_preflight_and_directory_landing_agree_across_homes(self):
        dest_home = self.base / "other-home"
        dest_home.mkdir()
        source = {"from_env": {"home": str(self.userhome)}, "ws": {"mode": "dir", "root": str(self.userhome / "notes")}}
        with mock.patch("pathlib.Path.home", return_value=dest_home), \
                mock.patch.object(facts.placement, "capacity", return_value=Capacity(mem_free_pct=50, disk_free_gb=50)), \
                mock.patch.object(facts.platform, "disk_free_gb", return_value=50), \
                mock.patch.object(facts.platform, "case_insensitive", return_value=False), \
                mock.patch.object(facts, "_tools", return_value={}):
            result = facts.dest_facts(self.ctx, {"name": "worker", "role": "agent"}, {"source_facts": source})
        self.assertEqual(result["dest"]["lands_at"], str(dest_home / "notes"))
        self.assertFalse(result["dest"]["path_taken"])

    def test_carried_role_requirements_are_checked_without_destination_framework(self):
        spec = {"name": "worker", "role": "agent", "worktree": {
            "requires_unattended": "required", "needs": {"host_tags": ["accelerator"]},
            "requires": {"commands": {"special-tool": {}}}}}
        with mock.patch.object(facts.placement, "capacity", return_value=Capacity(mem_free_pct=50, disk_free_gb=50)), \
                mock.patch.object(facts.platform, "disk_free_gb", return_value=50), \
                mock.patch.object(facts.platform, "case_insensitive", return_value=False), \
                mock.patch.object(facts, "_tools", return_value={"special-tool": None}):
            result = facts.dest_facts(self.ctx, spec, {})
        rows = {c.id: c.level for c in checks.run_dest(result, {})}
        for key in ("dest.permissions", "dest.capacity", "dest.tools"):
            self.assertEqual(rows[key], "fail")

    def test_handoff_supports_runtime_below_exact_resume_minimum(self):
        result = checks.run_dest({"session": {"strategy": "handoff", "dest_cli": {
            "installed": True, "logged_in": True, "version": "1.0", "min_version": "2.0"}}}, {})
        self.assertNotEqual(next(c for c in result if c.id == "session.dest_cli").level, "fail")

    def test_dependency_rebuild_cannot_change_previously_clean_tracked_files(self):
        manifest = self.snap()
        landed = self.land(manifest)
        rec = records._new(MID, "dst", "staged", name="worker", spec={"name": "worker"},
                           source="box-a", to="box-b", created=[])
        records.save(MID, "dst", rec)
        def rebuild(*args):
            (Path(landed["root"]) / "same.txt").write_text("unexpected rebuild change\n")
            return []
        with mock.patch.object(records, "_verify_bundle", return_value=(manifest, [])), \
                mock.patch.object(hostops.workspace, "land", return_value=landed), \
                mock.patch.object(hostops, "_rehydrate", side_effect=rebuild):
            with self.assertRaises(errors.AirshipError) as exc:
                hostops._prepare(self.ctx, MID)
        self.assertIn("unexpected tracked change", exc.exception.message)
        self.assertEqual(records.load(MID, "dst")["state"], "staged")
        self.assertEqual((self.repo / "same.txt").read_text(), "base\n")


class TestHostRecovery(unittest.TestCase):
    setUp = host_fixture.TestHostOps.setUp
    rec = host_fixture.TestHostOps.rec

    def test_permission_dialog_verifies_and_queues_resume_once(self):
        self.rec("dst", "prepared", fence={"id": MID, "state": "committing"},
                 manifest={"session": {"id": "same-session", "strategy": "resume"}})
        state.update("worker", role="agent", pane_id=self.row.pane_id)
        blocked = Blocked(kind="permission", text="Allow tool?", options=["Yes", "No"])
        with mock.patch.object(self.rt, "blocked", return_value=blocked), \
                mock.patch.object(hostops, "_start", return_value=self.u):
            result = hostops.run_op(self.ctx, "commit", MID, {"job": True})
            hostops.run_op(self.ctx, "commit", MID, {"job": True})
        self.assertEqual(result["state"], "live")
        self.assertEqual(self.server.sent, [])
        self.assertEqual(len(state.get("worker")["outbox"]), 1)
        self.assertEqual(state.get("worker")["outbox"][0]["id"], f"move:{MID}:go")

    def test_stale_runner_hold_cannot_verify(self):
        self.spec["kind"] = "runner"
        self.rec("dst", "prepared", fence={"id": MID, "state": "committing"})
        state.update("worker", role="agent", pane_id=self.row.pane_id)
        store.write_json(paths.unit_dir("worker") / "exec.json", {"step": {"held_at": self.clock.time() - 10}})
        with mock.patch.object(hostops, "_start", return_value=self.u), mock.patch.object(hostops, "_go_prompt") as go:
            with self.assertRaises(errors.AirshipError):
                hostops.run_op(self.ctx, "commit", MID, {"job": True})
        self.assertEqual(records.load(MID, "dst")["state"], "aborted")
        go.assert_not_called()

    def test_changed_prepared_workspace_never_starts(self):
        self.rec("dst", "prepared", fence={"id": MID, "state": "committing"},
                 cwd=self.tmp.name, ws_digest_prepared="verified digest")
        with mock.patch.object(hostops, "_workspace_digest", return_value="changed digest"), \
                mock.patch.object(hostops, "_start") as start:
            with self.assertRaises(errors.AirshipError) as exc:
                hostops.run_op(self.ctx, "commit", MID, {"job": True})
        self.assertEqual(exc.exception.code, "preflight_failed")
        self.assertEqual(records.load(MID, "dst")["state"], "aborted")
        start.assert_not_called()

    def test_verified_runner_reboot_requires_a_new_exec_hold(self):
        self.spec.update(kind="runner", runtime=None, worktree={"runtime_none": True})
        rec = self.rec("dst", "verified", fence={"id": MID, "state": "committing"})
        rec["pane"] = self.row.pane_id
        records.save(MID, "dst", rec)
        self.row.pane_dead = True
        state.update("worker", role="agent", pane_id=self.row.pane_id, settings={"move_id": MID})
        def start(*args):
            self.row = self.server.new_session("worker", ["fake-runner"], cwd=self.tmp.name)
            self.u.runtime = None
            self.u.pane_id, self.u.pane_pid, self.u.target = self.row.pane_id, self.row.pane_pid, self.row.target
            state.update("worker", role="agent", pane_id=self.row.pane_id, exec_held_at=self.clock.time(), settings={"move_id": MID})
            return self.u
        with mock.patch.object(hostops, "_start", side_effect=start), mock.patch.object(hostops, "_go_prompt"):
            result = hostops._commit(self.ctx, MID)
        self.assertEqual(result["state"], "live")

    def test_freeze_intent_crash_self_heals(self):
        self.ctx.cfg.raw["moves"] = {"self_heal_min": 1}
        self.rec("src", "quiescing", freeze_intent_at=self.clock.time() - 100, driver={"beat": self.clock.time() - 100})
        with mock.patch.object(hostops, "run_op", return_value={}) as op, mock.patch.object(gc.notify, "emit"):
            self.assertEqual(gc.self_heal(self.ctx), [MID])
        op.assert_called_once_with(self.ctx, "rollback", MID, {})

    def test_handoff_request_is_once_and_waits_for_fresh_file(self):
        rec = self.rec("src", "quiescing", opts={"carry": "handoff"})
        path = paths.unit_dir("worker") / "handoff.md"
        store.write_text(path, "stale")
        os.utime(path, (self.clock.time() - 10,) * 2)
        pv = PaneView(row=self.row, procs=[], capture=self.server.capture)
        obs = Observation(activity="idle", turn_active=False)
        state.update("worker", role="agent", pane_id=self.row.pane_id)
        self.assertTrue(hostops._handoff(rec, self.rt, self.u, self.server, pv, obs))
        self.assertTrue(hostops._handoff(rec, self.rt, self.u, self.server, pv, obs))
        self.assertEqual(len(self.server.sent), 1)
        store.write_text(path, "fresh handoff")
        self.assertEqual(hostops._handoff(rec, self.rt, self.u, self.server, pv, obs), "")

    def test_handoff_times_out_while_turn_is_active(self):
        rec = self.rec("src", "quiescing", opts={"carry": "handoff"}, handoff_requested_at=self.clock.time() - 301)
        pv = PaneView(row=self.row, procs=[], capture=self.server.capture)
        with self.assertRaises(errors.AirshipError) as exc:
            hostops._handoff(rec, self.rt, self.u, self.server, pv, Observation(activity="working", turn_active=True))
        self.assertEqual(exc.exception.code, "idle_timeout")

    def test_runner_without_runtime_stays_without_runtime_on_move(self):
        self.spec.update(kind="runner", runtime=None, worktree={"runtime_none": True})
        rec = self.rec("dst", "prepared")
        with mock.patch.object(hostops.units, "start", return_value=self.u) as launch:
            hostops._start(self.ctx, rec)
        self.assertEqual(launch.call_args.args[1].worktree, {"runtime_none": True})

    def test_runner_metadata_survives_without_creating_another_worktree(self):
        self.spec["worktree"] = {"vars": {"step": "continue"}, "requires_unattended": "required"}
        rec = self.rec("dst", "prepared")
        with mock.patch.object(hostops.units, "start", return_value=self.u) as launch:
            hostops._start(self.ctx, rec)
        spec = launch.call_args.args[1]
        self.assertEqual(spec.worktree, self.spec["worktree"])
        self.assertEqual(spec.cwd_strategy, "caller")
        self.assertIsNone(spec.permission)

    def test_dependency_commands_and_environment_map_across_homes(self):
        source = str(Path(self.tmp.name) / "source")
        dest = str(Path(self.tmp.name) / "dest")
        rec = self.rec("dst", "staged", cwd=dest, path_map={source: dest})
        manifest = {"deps": [{"id": "install", "argv": [source + "/bin/tool", source + "/src/app"],
                              "env": {"TOOLS": source + "/tools"}}]}
        with mock.patch.object(hostops.deps, "run", return_value=[]) as run:
            hostops._rehydrate(self.ctx, rec, manifest)
        job = run.call_args.args[0][0]
        self.assertEqual(job["argv"], [dest + "/bin/tool", dest + "/src/app"])
        self.assertEqual(job["env"]["TOOLS"], dest + "/tools")
        self.assertEqual(job["env"]["AIRSHIP_MOVE_ID"], MID)

    def test_source_move_status_has_start_time_without_driver_cache(self):
        rec = records._new(MID, "src", "frozen", name="worker", source="box-a", to="box-b")
        records.save(MID, "src", rec)
        self.assertEqual(api._row(MID)["since"], rec["created"])

    def test_empty_fresh_and_handoff_sessions_need_no_transcript(self):
        for strategy in ("fresh", "handoff"):
            with self.subTest(strategy=strategy):
                self.rec("dst", "staged")
                manifest = {"session": {"strategy": strategy, "files": []}, "workspace": {"mode": "none"}}
                landed = {"cwd": self.tmp.name, "root": self.tmp.name, "created": [], "path_map": {}}
                with mock.patch.object(records, "_verify_bundle", return_value=(manifest, [])), \
                        mock.patch.object(hostops.workspace, "land", return_value=landed), \
                        mock.patch.object(hostops.workspace, "verify", return_value=[]), \
                        mock.patch.object(hostops, "_workspace_digest", side_effect=AssertionError("must not hash the destination home")), \
                        mock.patch.object(hostops, "_rehydrate", return_value=[]), \
                        mock.patch.object(self.rt, "verify_session_files", return_value="missing transcript") as verify:
                    self.assertEqual(hostops._prepare(self.ctx, MID)["state"], "prepared")
                verify.assert_not_called()

    def test_queued_resume_is_not_sent_again_after_dialog_closes(self):
        rec = self.rec("dst", "verified")
        state.update("worker", role="agent", pane_id=self.row.pane_id,
                     outbox=[{"id": f"move:{MID}:go", "text": "continue"}])
        with mock.patch.object(self.rt, "blocked", return_value=None):
            hostops._go_prompt(rec, "continue")
        self.assertEqual(self.server.sent, [])
        self.assertEqual(len(state.get("worker")["outbox"]), 1)

    def test_prepare_discards_source_hold_timestamps(self):
        self.rec("dst", "staged")
        control = paths.move_file(MID, "") / "unit"
        store.write_json(control / "exec.json", {"held_at": self.clock.time() + 1000,
                         "step": {"held_at": self.clock.time() + 1000, "session_id": "old-session"}})
        manifest = {"session": {"strategy": "fresh"}, "workspace": {"mode": "none"}}
        landed = {"cwd": self.tmp.name, "root": self.tmp.name, "created": [], "path_map": {}}
        with mock.patch.object(records, "_verify_bundle", return_value=(manifest, [])), \
                mock.patch.object(hostops.workspace, "land", return_value=landed), \
                mock.patch.object(hostops.workspace, "verify", return_value=[]), \
                mock.patch.object(hostops, "_workspace_digest", return_value="digest"), \
                mock.patch.object(hostops, "_rehydrate", return_value=[]):
            hostops._prepare(self.ctx, MID)
        self.assertEqual(store.read_json(paths.unit_dir("worker") / "exec.json"), {"step": {"session_id": "old-session"}})

    def test_finalize_removes_only_the_unchanged_import_ref(self):
        rec = self.rec("dst", "live")
        rec["created"] = [{"kind": "ref", "repo": "objects", "name": "refs/airship/moves/" + MID, "head": "tip"},
                          {"kind": "ref", "repo": "objects", "name": "refs/remotes/upstream/topic", "head": "tip"}]
        with mock.patch("airship.repo.git.git", return_value=util.Proc(0, "", "")) as git, \
                mock.patch("airship.core.delivery.flush_outbox"):
            hostops._finalize(self.ctx, rec)
        git.assert_called_once_with("objects", "update-ref", "-d", "refs/airship/moves/" + MID, "tip")


class TestStreamModes(unittest.TestCase):
    setUp = stream_fixture.TestStream.setUp

    def test_group_writable_control_files_survive_verified_stream(self):
        root = paths.move_file(MID, "")
        root.mkdir(parents=True)
        file = root / "runner.json"
        file.write_bytes(b"{}")
        file.chmod(0o664)
        sha = records._write_manifest(root, {"id": MID, "source_stopped_at": 100})
        records.save(MID, "src", records._new(MID, "src", "snapshotted", manifest_sha256=sha))
        wire = io.BytesIO()
        stream.send(self.ctx, MID, wire)
        import shutil
        shutil.rmtree(root)
        records.save(MID, "dst", records._new(MID, "dst", "reserved", manifest_sha256=sha))
        self.assertEqual(stream.recv(self.ctx, MID, io.BytesIO(wire.getvalue()))["state"], "staged")
        self.assertEqual(file.stat().st_mode & 0o777, 0o664)
