"""Session windows, lifecycle threshold repair and validation using synthetic runtime data."""
import tests

import argparse
import json
from dataclasses import replace
from pathlib import Path
from unittest.mock import patch

from airship import config, paths, store
from airship.core import adopt, history, models, refresh, state, status, tick, units
from airship.model import Activity, LaunchSpec, Observation, UnitSpec
from airship.runtimes.base import ModelInfo
from airship.runtimes.claude.adapter import Claude
from airship.runtimes.claude.statusline import _record
from airship.runtimes.codex.adapter import Codex
from airship.runtimes.codex.roster import roster
from tests.unit.test_units import UnitFixture
from tests.unit.test_runtimes_base import _RuntimeTest

FIXTURES = Path(__file__).parent / "fixtures/context"


class TestSessionWindows(_RuntimeTest):
    def test_claude_native_shape_without_rate_limits_and_strict_window_types(self):
        payload = json.loads((FIXTURES / "claude-extended.json").read_text())
        state.update("sample", runtime="claude", session_id=payload["session_id"], launch_id="launch-one")
        _record("claude", "sample", "launch-one", payload)
        saved = state.get("sample")
        self.assertEqual(Claude().observed_window(saved), 1_000_000)
        self.assertNotIn("usage_snapshot", saved)
        self.assertEqual(set(saved["context_snapshot"]), {"session_id", "model", "window", "observed_at"})
        for value in (None, True, "1000000", 0, -1, 1.5):
            with self.subTest(value=value):
                payload["context_window"]["context_window_size"] = value
                _record("claude", "sample", "launch-one", payload)
                self.assertEqual(Claude().observed_window(state.get("sample")), 1_000_000)
        self.assertIsNone(Claude().observed_window({**saved, "session_id": "different-session"}))

    def test_claude_observations_remain_session_local(self):
        payload = json.loads((FIXTURES / "claude-extended.json").read_text())
        for fields, launch in (({"session_id": "different"}, "launch-one"), ({}, "old-launch"),
                ({"move": {"role": "source"}}, "launch-one"), ({"in_place": True}, "launch-one")):
            with self.subTest(fields=fields):
                store.write_json(paths.unit_state("sample"), {"name": "sample", "runtime": "claude",
                    "session_id": payload["session_id"], "launch_id": "launch-one", **fields})
                _record("claude", "sample", launch, payload)
                self.assertNotIn("context_snapshot", state.get("sample"))

    def codex_rollout(self):
        records = (FIXTURES / "codex-extended.jsonl").read_text()
        sid = json.loads(records.splitlines()[0])["payload"]["id"]
        path = self.root / "codex/sessions" / ("rollout-example-" + sid + ".jsonl")
        path.parent.mkdir(parents=True)
        path.write_text(records)
        return path, sid

    def test_codex_exact_session_window_overrides_stale_roster_and_resume_sizing(self):
        path, sid = self.codex_rollout()
        rt = Codex()
        entry = ModelInfo(id="example-extended", window=200000, max_window=200000, compact_pct=.95,
                          sources=["roster"], window_source="roster")
        with patch.object(rt, "_model", return_value=entry), patch.object(rt, "probe", return_value={}):
            self.assertEqual(rt.observed_window({"session_id": sid}), 1_000_000)
            plan = rt.resume(LaunchSpec("sample", "agent", str(self.root), str(paths.unit_dir("sample")),
                model=entry.id, ctx_limit=350000, resume_id=sid))
            self.assertIn("model_context_window=1000000", plan.argv)
            self.assertIn("model_auto_compact_token_limit=350000", plan.argv)
            self.assertIsNone(rt.observed_window({"session_id": sid, "model": "another-model"}))
            self.assertIsNone(rt.observed_window({"session_id": "22222222-2222-2222-2222-222222222222", "transcript": str(path)}))
            with path.open("a") as stream:
                stream.write('{"type":"turn_context","payload":{"model":"another-model"}}\n')
            self.assertIsNone(rt.observed_window({"session_id": sid}))
            path.write_text('{"type":"session_meta","payload":{"id":"' + sid + '"}}\ninvalid\n')
            self.assertIsNone(rt.observed_window({"session_id": sid}))

    def test_codex_roster_has_native_window_source_and_no_provider(self):
        with patch("airship.runtimes.codex.roster.debug_models", return_value=[{"slug": "example", "context_window": 500000}]):
            entry = roster(refresh=True)[0]
        self.assertIsNone(entry.provider)
        self.assertEqual(entry.window_source, "roster")


class TestContextLifecycle(UnitFixture):
    def observe_window(self, unit, window):
        state.update(unit.name, context_snapshot={"session_id": unit.session_id, "window": window})

    def test_in_place_adoption_saves_derived_policy_and_follows_observation(self):
        row = self.foreign_pane()
        with patch.object(self.rt, "context_window", return_value=200000):
            u = adopt.adopt(self.ctx, "default:" + row.pane_id)
        saved = state.get(u.name)
        self.assertEqual((saved["ctx_limit"], saved["ctx_limit_source"]), (140000, "derived:70%"))
        spec = store.read_json(paths.unit_dir(u.name) / "spec.json")
        self.assertEqual((spec["ctx_limit"], spec["ctx_limit_source"]), (140000, "derived:70%"))
        self.observe_window(u, 1000000)
        tick.tick(self.ctx, fast=True)
        self.assertEqual(state.get(u.name)["ctx_limit"], 700000)
        self.assertEqual(state.get(u.name)["pane_pid"], row.pane_pid)

    def test_reparent_keeps_the_existing_units_context_policy(self):
        for source, limit, expected in (("derived:60%", 120000, 600000), ("explicit", 200000, 200000)):
            with self.subTest(source=source):
                row = self.foreign_pane(session="scratch-" + str(limit))
                u = adopt.adopt(self.ctx, "default:" + row.pane_id)
                state.update(u.name, ctx_limit=limit, ctx_limit_source=source)
                self.observe_window(u, 1000000)
                new = adopt.adopt(self.ctx, "default:" + row.pane_id, name=u.name, role="orchestrator", mode="reparent")
                self.assertEqual((state.get(new.name)["ctx_limit"], state.get(new.name)["ctx_limit_source"]), (expected, source))
                spec = store.read_json(paths.unit_dir(new.name) / "spec.json")
                self.assertEqual((spec["ctx_limit"], spec["ctx_limit_source"]), (expected, source))

    def test_saved_policy_is_not_an_explicit_flag_even_without_resume_id(self):
        for model, old, expected in (("stub-small", 200000, 140000), ("stub-large", 140000, 700000)):
            with self.subTest(model=model):
                u = units.start(self.ctx, UnitSpec(name=model, runtime="fake", cwd=self.cwd,
                    model=model, ctx_limit=old, ctx_limit_source="derived:70%"))
                self.assertEqual((state.get(u.name)["ctx_limit"], state.get(u.name)["ctx_limit_source"]), (expected, "derived:70%"))

    def test_operator_and_config_percentages_retain_their_share(self):
        for flags in ({"ctx_limit": "60%"}, {}):
            with self.subTest(flags=flags):
                self.cfg.raw["context"] = {"fake": {"limit": "60%"}}
                result = models.resolve(self.ctx, "agent", "fake", {"model": "stub-small", **flags})
                self.assertEqual((result["ctx_limit"], result["ctx_limit_source"]), (120000, "derived:60%"))
                resumed = models.resolve(self.ctx, "agent", "fake", {"state": {**result,
                    "session_id": "session", "context_snapshot": {"session_id": "session", "window": 1000000}}})
                self.assertEqual((resumed["ctx_limit"], resumed["ctx_limit_source"]), (600000, "derived:60%"))

    def test_configured_absolute_limit_survives_observation_and_reparent(self):
        self.cfg.raw["context"] = {"fake": {"limit": 200000}}
        row = self.foreign_pane()
        with patch.object(self.rt, "context_window", return_value=200000):
            u = adopt.adopt(self.ctx, "default:" + row.pane_id)
        self.observe_window(u, 1000000)
        new = adopt.adopt(self.ctx, "default:" + row.pane_id, name=u.name, mode="reparent")
        self.assertEqual((state.get(new.name)["ctx_limit"], state.get(new.name)["ctx_limit_source"]),
                         (200000, "config:context.fake.limit"))

    def test_move_launch_and_rollback_keep_policy_and_honor_new_limit(self):
        from airship.moves import hostops
        for rollback, override, source, expected in ((False, None, "derived:60%", 600000),
                (True, None, "derived:60%", 600000), (False, 350000, "explicit", 350000),
                (False, None, "explicit", 200000)):
            with self.subTest(rollback=rollback, override=override, source=source):
                name = "moved-" + str(rollback) + str(expected)
                spec = UnitSpec(name=name, runtime="fake", cwd=self.cwd, model="stub-large",
                    model_source="explicit", ctx_limit=200000, ctx_limit_source="explicit" if expected == 200000 else "derived:60%")
                rec = {"id": "move-example", "name": name, "spec": {**spec.to_json(), "session_id": "same-session"},
                       "opts": {"ctx_limit": override}, "path_map": {}}
                u = hostops._start(self.ctx, rec, rollback=rollback)
                self.assertEqual((state.get(u.name)["ctx_limit"], state.get(u.name)["ctx_limit_source"]), (expected, source))

    def test_move_preflight_uses_the_same_session_window_as_launch(self):
        from airship.moves import facts
        spec = {"name": "moved", "runtime": "fake", "role": "agent", "model": "stub-small",
                "model_source": "explicit", "ctx_limit": 350000, "ctx_limit_source": "explicit",
                "session_id": "same-session", "context_snapshot": {"session_id": "same-session", "window": 1000000}}
        with patch.object(facts, "_tools", return_value={}), patch.object(facts.platform, "case_insensitive", return_value=False):
            dest = facts.dest_facts(self.ctx, spec, {})
            overridden = facts.dest_facts(self.ctx, spec, {"model": "stub-small"})
        self.assertFalse(dest["session"]["ctx_limit"]["invalid"])
        self.assertEqual(dest["session"]["ctx_limit"]["window"], 1000000)
        self.assertTrue(overridden["session"]["ctx_limit"]["invalid"])

    def test_history_fallback_carries_source_when_spec_is_missing(self):
        u = self.launch(model="stub-small")
        paths.unit_dir(u.name).joinpath("spec.json").unlink()
        record = history.archive(u)
        self.assertEqual(record.spec["ctx_limit_source"], "derived:70%")

    def test_tick_repairs_uninitialized_adoption_without_typing_or_restarting(self):
        u = self.launch(model="stub-small")
        state.update(u.name, origin="adopted", ctx_limit=None, ctx_limit_source=None)
        self.observe_window(u, 1000000)
        self.server.calls.clear()
        with patch.object(units, "restart") as restart, patch.object(refresh, "request") as request:
            tick.tick(self.ctx, fast=True)
        self.assertEqual((state.get(u.name)["ctx_limit"], state.get(u.name)["ctx_limit_source"]), (700000, "derived:70%"))
        restart.assert_not_called()
        request.assert_not_called()
        self.assertFalse(any(verb in ("send-keys", "respawn-pane", "kill-pane") for verb, _ in self.server.calls))

    def test_ambiguous_legacy_explicit_limit_is_preserved(self):
        u = self.launch(role="orchestrator", model="stub-small", ctx_limit=200000)
        state.update(u.name, origin="adopted")
        self.observe_window(u, 1000000)
        tick.tick(self.ctx, fast=True)
        units.restart(self.ctx, u.name)
        self.assertEqual((state.get(u.name)["ctx_limit"], state.get(u.name)["ctx_limit_source"]), (200000, "explicit"))
    def test_reparented_unit_rederives_later_observations_on_both_ticks(self):
        row = self.foreign_pane()
        self.rt.caps = replace(self.rt.caps, roster_source="merged")
        with patch.object(self.rt, "context_window", return_value=200000):
            u = adopt.adopt(self.ctx, "default:" + row.pane_id, role="orchestrator", mode="reparent")
            self.assertEqual(state.get(u.name)["ctx_limit"], 140000)
            self.assertEqual(state.get(u.name)["window_source"], "assumed")
            self.server.screens[u.pane_id] = ">"
            state.update(u.name, ctx_tokens=300000, auto=False)
            before = state.get(u.name)
            launched = len(self.rt.launched)
            for fast, window in ((True, 1000000), (False, 800000)):
                with self.subTest(fast=fast):
                    self.observe_window(u, window)
                    calls = list(self.server.calls)
                    result = tick.tick(self.ctx, fast=fast)
                    self.assertFalse(any(a.get("step") == "error" for a in result), result)
                    saved = state.get(u.name)
                    self.assertEqual((saved["ctx_window"], saved["window_source"], saved["ctx_limit"]),
                                     (window, "observed", window * 70 // 100))
                    self.assertEqual(saved["ctx_limit_source"], "derived:70%")
                    self.assertEqual(saved["phase"], "")
                    self.assertFalse(saved.get("refresh"))
                    for key in ("session_id", "launch_id", "pane_pid", "started"):
                        self.assertEqual(saved[key], before[key])
                    self.assertEqual(len(self.rt.launched), launched)
                    self.assertFalse(any(verb in ("paste-buffer", "send-keys", "respawn-pane", "new-session", "kill-pane", "kill-session")
                                         for verb, _ in self.server.calls[len(calls):]))
                    spec = store.read_json(paths.unit_dir(u.name) / "spec.json")
                    self.assertEqual((spec["ctx_limit"], spec["ctx_limit_source"]),
                                     (window * 70 // 100, "derived:70%"))

    def test_window_decrease_below_usage_waits_for_normal_stop_check(self):
        u = self.launch(role="orchestrator", model="stub-large")
        state.update(u.name, ctx_tokens=300000)
        self.observe_window(u, 200000)
        calls = len(self.server.calls)
        launched = len(self.rt.launched)
        for fast in (True, False):
            result = tick.tick(self.ctx, fast=fast)
            self.assertFalse(any(a.get("step") == "error" for a in result), result)
        data = status.unit_json(u, Activity("idle"), Observation(ctx_tokens=300000))
        self.assertEqual((data["ctx_window"], data["ctx_limit"]), (200000, 140000))
        self.assertEqual(state.get(u.name)["phase"], "")
        self.assertFalse(state.get(u.name).get("refresh"))
        self.assertEqual(len(self.rt.launched), launched)
        self.assertFalse(any(verb in ("paste-buffer", "send-keys", "respawn-pane", "new-session", "kill-pane", "kill-session")
                             for verb, _ in self.server.calls[calls:]))
        # The corrected threshold applies at the next normal turn boundary.
        with patch.object(self.rt, "ctx_tokens", return_value=300000):
            self.assertEqual(refresh.on_stop(u.name, {})["decision"], "block")
        self.assertEqual(state.get(u.name)["phase"], "handoff")

    def test_tick_and_status_preserve_explicit_limits_for_any_window(self):
        u = self.launch(model="stub-large", ctx_limit=350000)
        for fast, window in ((True, 1000000), (False, 200000)):
            with self.subTest(window=window):
                self.observe_window(u, window)
                tick.tick(self.ctx, fast=fast)
                data = status.unit_json(u, Activity("idle"), Observation())
                self.assertEqual((data["ctx_window"], data["ctx_limit"], data["ctx_limit_source"]),
                                 (window, 350000, "explicit"))
                spec = store.read_json(paths.unit_dir(u.name) / "spec.json")
                self.assertEqual((spec["ctx_limit"], spec["ctx_limit_source"]), (350000, "explicit"))

    def test_tick_reconciliation_respects_dry_run_move_and_refresh_fences(self):
        u = self.launch(model="stub-small")
        self.observe_window(u, 1000000)
        before = state.get(u.name)
        spec = (paths.unit_dir(u.name) / "spec.json").read_bytes()
        tick.tick(self.ctx, fast=True, dry=True)
        self.assertEqual(state.get(u.name), before)
        self.assertEqual((paths.unit_dir(u.name) / "spec.json").read_bytes(), spec)
        for fields in ({"move": {"id": "move-example"}}, {"move": None, "phase": "handoff"}):
            state.update(u.name, **fields)
            tick.tick(self.ctx, fast=True)
            self.assertEqual(state.get(u.name)["ctx_limit"], 140000)

    def test_status_alone_rederives_new_window(self):
        u = self.launch(model="stub-small")
        self.observe_window(u, 1000000)
        data = status.unit_json(u, Activity("working"), Observation())
        self.assertEqual((data["ctx_window"], data["window_source"], data["ctx_limit"]),
                         (1000000, "observed", 700000))
        self.assertEqual(state.get(u.name)["phase"], "")

    def test_first_observation_repairs_derived_limit_and_prevents_premature_refresh(self):
        u = self.launch(role="orchestrator", model="stub-small")
        self.assertEqual(state.get(u.name)["ctx_limit"], 140000)
        self.observe_window(u, 1_000_000)
        with patch.object(self.rt, "ctx_tokens", return_value=171594):
            self.assertIsNone(refresh.on_stop(u.name, {}))
        saved = state.get(u.name)
        self.assertEqual((saved["ctx_window"], saved["window_source"], saved["ctx_limit"]), (1000000, "observed", 700000))
        self.assertEqual(saved["phase"], "")
        self.assertEqual(saved["ctx_limit_source"], "derived:70%")
        self.assertEqual(store.read_json(paths.unit_dir(u.name) / "spec.json")["ctx_limit"], 700000)
        data = status.unit_json(u, Activity("idle"), Observation())
        self.assertEqual((data["ctx_limit"], data["window_source"]), (700000, "observed"))

    def test_resume_rederives_threshold_and_preserves_source_across_restarts(self):
        u = self.launch(model="stub-small")
        self.observe_window(u, 1_000_000)
        for _ in range(2):
            units.restart(self.ctx, u.name)
            self.assertEqual(self.rt.launched[-1].ctx_limit, 700000)
            self.assertEqual(state.get(u.name)["ctx_limit_source"], "derived:70%")

    def test_explicit_limit_preserved_or_clamped_on_smaller_window(self):
        u = self.launch(model="stub-large", ctx_limit=350000)
        self.observe_window(u, 1000000)
        units.restart(self.ctx, u.name)
        self.assertEqual(state.get(u.name)["ctx_limit"], 350000)
        self.observe_window(u, 200000)
        units.restart(self.ctx, u.name)
        self.assertEqual(self.rt.launched[-1].ctx_limit, 200000)
        self.assertEqual(state.get(u.name)["ctx_limit_source"], "explicit")

    def test_set_validates_against_observed_window_including_dry_run(self):
        u = self.launch(model="stub-small")
        self.observe_window(u, 1000000)
        args = argparse.Namespace(target=u.name, model=None, effort=None, ctx_limit="350k", apply="next-restart")
        units.cmd_set(self.ctx, args)
        self.assertEqual(state.get(u.name)["ctx_limit"], 350000)
        args.ctx_limit = "1001k"
        self.assertCode("invalid_ctx_limit", units.cmd_set, self.ctx, args)
        self.ctx.dry_run = True
        self.assertCode("invalid_ctx_limit", units.cmd_set, self.ctx, args)

    def test_unknown_window_hint_and_unvalidated_absolute_limit_warning(self):
        u = self.launch(model="unlisted")
        args = argparse.Namespace(target=u.name, model=None, effort=None, ctx_limit="70%", apply="next-restart")
        exc = self.assertCode("invalid_ctx_limit", units.cmd_set, self.ctx, args)
        self.assertIn("configure models.", exc.hint)
        args.ctx_limit = "350k"
        units.cmd_set(self.ctx, args)
        self.assertTrue(any("window is unknown" in warning["message"] for warning in self.ctx.warnings))

    def test_observation_derives_previously_unknown_window_without_changing_native_policy(self):
        u = self.launch(model="unlisted")
        self.assertIsNone(state.get(u.name)["ctx_limit"])
        self.observe_window(u, 1000000)
        self.assertEqual(models._refresh_context(self.ctx, u.name)["ctx_limit"], 700000)
        from airship.runtimes.base import RuntimeCaps
        self.rt.caps = RuntimeCaps(True, True, "compact", True, True, "native")
        native = self.launch(name="native", model="stub-small")
        self.cfg.raw["context"] = {"fake": {"limit_pct": 70}}
        self.observe_window(native, 1000000)
        self.assertIsNone(models._refresh_context(self.ctx, native.name)["ctx_limit"])

    def test_changed_model_and_fresh_restart_discard_old_observation(self):
        u = self.launch(model="stub-small")
        self.observe_window(u, 1000000)
        state.update(u.name, pending={"model": "stub-large", "apply": "now"})
        units.restart(self.ctx, u.name)
        self.assertIsNone(state.get(u.name)["context_snapshot"])
        self.observe_window(u, 500000)
        units.restart(self.ctx, u.name, fresh=True)
        self.assertEqual(state.get(u.name)["ctx_window"], 1000000)
        self.assertIsNone(state.get(u.name)["context_snapshot"])

    def test_adopt_resolves_exact_session_window(self):
        row = self.foreign_pane()
        with patch.object(self.rt, "observed_window", side_effect=lambda saved: 1000000 if saved.get("session_id") == "known-session" else None):
            u = adopt.adopt(self.ctx, "default:" + row.pane_id, role="orchestrator", mode="reparent")
        self.assertEqual((state.get(u.name)["ctx_window"], state.get(u.name)["ctx_limit"]), (1000000, 700000))

    def test_configured_window_then_assumption_fallback(self):
        self.cfg.raw["models"] = {"fake": {"windows": {"stub-small": 500000}}}
        resolved = models.resolve(self.ctx, "agent", "fake", {"model": "stub-small"})
        self.assertEqual((resolved["ctx_window"], resolved["window_source"]), (500000, "config"))
        with patch.object(self.rt, "context_window", return_value=200000):
            resolved = models.resolve(self.ctx, "agent", "fake", {"model": "unlisted"})
        self.assertEqual((resolved["ctx_window"], resolved["window_source"]), (200000, "roster"))

    def test_compact_validation_uses_full_window_for_percent_and_maximum_for_tokens(self):
        from airship.runtimes.base import RuntimeCaps
        self.rt.caps = RuntimeCaps(True, True, "compact", True, True, "native")
        self.rt.models = [ModelInfo(id="sized", window=400000, max_window=1000000, compact_pct=.9)]
        result = models.resolve(self.ctx, "agent", "fake", {"model": "sized", "ctx_limit": "70%"})
        self.assertEqual(result["ctx_limit"], 280000)
        result = models.resolve(self.ctx, "agent", "fake", {"model": "sized", "ctx_limit": "700k"})
        self.assertEqual(result["ctx_limit"], 700000)
        self.assertCode("invalid_ctx_limit", models.resolve, self.ctx, "agent", "fake", {"model": "sized", "ctx_limit": "871k"})
