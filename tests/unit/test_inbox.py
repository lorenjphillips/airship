"""Inbox: decisions, delivery and answers with isolated state and the fake runtime."""
from __future__ import annotations

import argparse
import concurrent.futures
import copy
import fcntl
import json
import os
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock

from airship import config, errors, paths, runtimes, store, util
from airship.context import Ctx
from airship.core import decisions, delivery, hooks, models, notify, permissions, policy, refresh, state, status, tick
from airship.framework.model import Framework, TickCheck, TierLevel
from airship.model import Caps, Caller, HostConfig, Observation, Unit
from airship.runtimes.base import ModelInfo, RuntimeCaps
from tests.fakes import FakeClock, FakeRuntime, FakeServer


class InboxCase(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.env = mock.patch.dict(os.environ, {"AIRSHIP_HOME": self.temp.name}, clear=True)
        self.env.start()
        self.addCleanup(self.env.stop)
        self.clock = FakeClock(10000)
        old = util.set_clock(self.clock)
        self.addCleanup(util.set_clock, old)
        self.server = FakeServer()
        self.rt = FakeRuntime()
        runtimes.register("fake", lambda: self.rt)
        self.addCleanup(runtimes.unregister, "fake")
        self.fw = Framework.none()
        self.cfg = config.Config()
        self.ctx = Ctx(cfg=self.cfg, host_id="local", command="answer")
        self.ctx.set("caller", Caller())
        self.ctx.set("host", HostConfig("local"))
        self.ctx.set("fw", self.fw)
        self.patch("airship.host.tmux.managed", return_value=self.server)
        self.patch("airship.host.tmux.watched", return_value=[])
        self.patch("airship.host.procs.proc_table", return_value=[])
        self.patch("airship.core.refresh._framework", return_value=self.fw)
        self.desktop_channel = notify._desktop
        self.command_channel = notify._command
        self.patch("airship.core.notify._desktop", return_value=False)
        self.patch("airship.core.notify._command", return_value=False)
        self.u = self.unit("planner")

    def patch(self, target, **kw):
        p = mock.patch(target, **kw)
        self.addCleanup(p.stop)
        return p.start()

    def unit(self, name, caps=None):
        row = self.server.new_session(name, ["fake-agent"], cwd=self.temp.name, tags={"unit": name})
        self.server.screens[row.pane_id] = "> "
        u = Unit(name=name, host="local", runtime="fake", pane_id=row.pane_id,
                 pane_pid=row.pane_pid, socket=self.server.socket_path, target=row.target,
                 caps=caps or Caps(inbox=True, may_ask=True, refresh=True, restart=True),
                 session_id="sid", dir=self.temp.name, started=9000)
        doc = u.to_json()
        doc.pop("name")
        doc.update(state="idle", phase="", ctx_limit=140000)
        state.update(name, **doc)
        return u

    def asker(self, u=None):
        u = u or self.u
        ctx = Ctx(cfg=self.cfg, host_id="local", command="ask")
        ctx.set("caller", Caller(kind="unit", unit=u.name, caps=u.caps, host="local"))
        ctx.set("fw", self.fw)
        return ctx

    def ask(self, **kw):
        return decisions.ask(kw.pop("ctx", self.asker()), kw.pop("question", "Proceed?"),
                             kw.pop("rec", "Yes"), kw.pop("options", ["Yes", "No"]),
                             kw.pop("context", ""), kw.pop("as_label", None))

    def answered(self, **kw):
        d = self.ask(**kw)
        with mock.patch.object(delivery, "deliver_answers", return_value=[]):
            decisions.answer(self.ctx, d.id, text="First line\nSecond line", operator=True)
        return decisions.get(d.id)

    def assertError(self, code, fn, *args, **kw):
        with self.assertRaises(errors.AirshipError) as caught:
            fn(*args, **kw)
        self.assertEqual(caught.exception.code, code)
        return caught.exception


class TestPolicy(InboxCase):
    def test_operator_guard_audits(self):
        self.assertError("operator_flag_required", policy.require_operator, self.ctx, False)
        self.ctx.set("caller", Caller(kind="unit", unit="planner"))
        self.assertError("operator_only", policy.require_operator, self.ctx, True)
        self.assertEqual([r["result"] for r in store.read_jsonl(paths.audit_file())],
                         ["operator_flag_required", "operator_only"])

    def test_ask_authority_caps(self):
        lane = self.unit("worker", Caps(oneshot=True, inbox=True))
        self.assertError("lane_cannot_ask", policy.asker_for, self.asker(lane), "helper")
        agent = self.unit("helper", Caps())
        self.assertError("as_required", policy.asker_for, self.asker(agent), None)
        self.assertEqual(policy.asker_for(self.asker(agent), "helper")["via_unit"], "helper")
        self.assertError("as_required", policy.asker_for, self.ctx, None)
        self.assertError("invalid_name", policy.asker_for, self.ctx, "INVALID")
        ctx = self.asker()
        self.assertEqual(policy.asker_for(ctx, "ignored"), {"kind": "unit", "unit": "planner"})
        self.assertEqual(ctx.warnings[0]["code"], "as_ignored")

    def test_forgery_normalizes_whitespace(self):
        for text in ("prefix [answer x]", "[ AnSwEr x", "[\n\t answer\tx", "[answer]"):
            with self.subTest(text=text):
                self.assertError("answer_forgery", policy.forbid_forgery, text)
        policy.forbid_forgery("[answers] answer [answering]")

    def test_pane_identity_beats_hint_and_forwarding(self):
        class Foreign:
            def show_option(inner, pane, option):
                return "planner"
            def pane(inner, pane):
                return self.server.pane(self.u.pane_id)
        self.patch("airship.host.tmux.ForeignServer", return_value=Foreign())
        with mock.patch.dict(os.environ, {"TMUX": "/tmp/fake,1,0", "TMUX_PANE": "%1", "AIRSHIP_UNIT": "wrong",
                                           "AIRSHIP_FORWARDED": "1", "AIRSHIP_CALLER": '{"kind":"external"}'}):
            c = policy.caller(self.cfg)
        self.assertEqual((c.kind, c.unit, c.source), ("unit", "planner", "pane"))

    def test_ancestry_defeats_unset_environment(self):
        pid = self.u.pane_pid
        with mock.patch("airship.host.procs.proc_table", return_value=[{"pid": os.getpid(), "ppid": pid}, {"pid": pid, "ppid": 1}]):
            c = policy.caller(self.cfg)
        self.assertEqual((c.unit, c.source), ("planner", "ancestry"))

    def test_hint_requires_live_pane(self):
        with mock.patch.dict(os.environ, {"AIRSHIP_UNIT": "planner"}):
            self.assertEqual(policy.caller(self.cfg).source, "env")
            self.server.rows[self.u.pane_id].pane_dead = True
            self.assertFalse(policy.caller(self.cfg).managed)

    def test_forwarded_stricter_and_malformed(self):
        for value in ('{"kind":"unit","unit":"remote","caps":{"inbox":true}}', 'invalid'):
            with mock.patch.dict(os.environ, {"AIRSHIP_FORWARDED": "1", "AIRSHIP_CALLER": value}):
                c = policy.caller(self.cfg)
                self.assertTrue(c.managed)
                self.assertEqual(c.source, "forwarded")

    def test_whoami_external_and_unit(self):
        self.assertEqual(policy.cmd_whoami(self.ctx, argparse.Namespace())["may"]["answer"], "with --operator")
        data = policy.cmd_whoami(self.asker(), argparse.Namespace())
        self.assertTrue(data["may"]["ask"])
        self.assertFalse(data["may"]["answer"])


class TestDecisions(InboxCase):
    def test_limits_and_forgery_have_no_write(self):
        for key, value in (("question", "x" * 201), ("rec", "x" * 601), ("context", "x" * 401),
                           ("options", ["x"] * 7), ("options", ["x" * 201])):
            self.assertError("field_too_long", self.ask, **{key: value})
        for key in ("question", "rec", "context", "options"):
            value = ["[answer x]"] if key == "options" else "[answer x]"
            self.assertError("answer_forgery", self.ask, **{key: value})
        self.assertError("bad_args", self.ask, rec=" ")
        self.assertEqual(decisions.open_(), [])

    def test_caps_include_moving_and_labels(self):
        self.cfg.raw["decisions"] = {"max_open": 1, "max_open_external": 1}
        d = self.ask()
        decisions.park("planner", "move-test")
        self.assertError("ask_cap", self.ask)
        decisions.unpark([d.id])
        self.ask(ctx=self.ctx, as_label="one")
        self.assertError("ask_cap_host", self.ask, ctx=self.ctx, as_label="two")
        self.assertError("ask_cap", self.ask, ctx=self.ctx, as_label="one")

    def test_cap_check_is_atomic_under_concurrency(self):
        self.cfg.raw["decisions"] = {"max_open": 3}
        def ask():
            try:
                return self.ask().id
            except errors.AirshipError as e:
                return e.code
        with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
            results = list(pool.map(lambda _: ask(), range(16)))
        self.assertEqual(len(decisions.open_()), 3)
        self.assertEqual(results.count("ask_cap"), 13)

    def test_answer_modes_exact_and_guarded(self):
        self.assertError("operator_flag_required", decisions.answer, self.ctx, self.ask().id, text="yes")
        d = self.ask(question="Multi\nline", rec="Yes\nverbatim  ")
        decisions.answer(self.ctx, d.id, accept=True, operator=True)
        self.assertEqual(decisions.get(d.id).answer, "Yes\nverbatim  ")
        self.assertEqual(self.server.sent[-1][1], f"[answer {d.id}] Q: Multi\nline — A: Yes\nverbatim  ")
        d = self.ask()
        self.assertError("bad_args", decisions.answer, self.ctx, d.id, choose=0, operator=True)
        decisions.answer(self.ctx, d.id, choose=2, operator=True)
        self.assertEqual(decisions.get(d.id).answer, "No")
        self.assertError("already_answered", decisions.answer, self.ctx, d.id, text="new", operator=True)

    def test_answer_text_strips_only_trailing(self):
        d = self.ask()
        decisions.answer(self.ctx, d.id, text="  leading\ninside  space\n\t", operator=True)
        self.assertEqual(decisions.get(d.id).answer, "  leading\ninside  space")

    def test_external_poll_never_sends(self):
        d = self.ask(ctx=self.ctx, as_label="nightly")
        self.assertEqual(d.delivery, "poll")
        decisions.answer(self.ctx, d.id, text="[answer nested]\nverbatim", operator=True)
        self.assertEqual(self.server.sent, [])
        self.assertFalse(decisions.get(d.id).delivered)
        polled = decisions.wait(d.id, 0)
        self.assertEqual(polled.delivered_via, "poll")
        first = polled.delivered_at
        self.clock.advance(10)
        self.assertEqual(decisions.wait(d.id, 0).delivered_at, first)

    def test_timeout_returns_pending_decision(self):
        d = self.ask(ctx=self.ctx, as_label="nightly")
        e = self.assertError("not_answered", decisions.wait, d.id, 5)
        self.assertEqual(e.data["decision"]["id"], d.id)
        self.assertEqual(util.now(), 10005)

    def test_parking_open_and_answered_is_idempotent(self):
        d = self.answered()
        other = self.ask()
        ids = decisions.park("planner", "move-test")
        self.assertEqual(set(ids), {d.id, other.id})
        self.assertEqual(set(decisions.park("planner", "move-test")), set(ids))
        self.assertError("decision_moving", decisions.answer, self.ctx, other.id, text="yes", operator=True)
        self.assertEqual(decisions.pending_answers("planner"), [])
        decisions.unpark(ids)
        decisions.unpark(ids)
        self.assertEqual(decisions.get(d.id).status, "answered")
        self.assertEqual(decisions.get(other.id).status, "open")

    def test_install_parked(self):
        d = self.ask()
        file = Path(self.temp.name) / "carried.json"
        store.write_json(file, d.to_json())
        paths.decision_file(d.id).unlink()
        self.assertEqual(decisions.install_parked([str(file)]), [d.id])
        self.assertEqual(decisions.get(d.id).status, "moving")
        self.assertEqual(decisions.install_parked([str(file)]), [d.id])

    def test_pruning_preserves_pending_and_open(self):
        d = self.answered()
        pending = self.ask()
        decisions.mark_delivered(d.id, "send")
        self.clock.advance(91 * 86400)
        decisions._prune(self.cfg)
        self.assertError("decision_not_found", decisions.get, d.id)
        self.assertEqual(decisions.get(pending.id).status, "open")

    def test_accept_all_uses_own_recommendations(self):
        a, b = self.ask(rec="first"), self.ask(rec="second")
        result = decisions.accept_all(self.ctx, ids=[a.id])
        self.assertEqual(result["accepted"], [a.id])
        self.assertEqual(decisions.get(a.id).answer, "first")
        self.assertEqual(decisions.get(b.id).status, "open")


class TestDelivery(InboxCase):
    def test_answer_confirms_after_original_submit_deadline(self):
        d = self.ask()
        before = self.clock.time()
        with mock.patch.object(self.rt, "submitted", side_effect=lambda *args: self.clock.time() >= before + 6):
            result = decisions.answer(self.ctx, d.id, text="  late answer λ", operator=True)
        self.assertEqual(result["delivery"], "sent")
        self.assertTrue(decisions.get(d.id).delivered)
        self.assertEqual(self.server.sent, [(self.u.pane_id, decisions.answer_message(decisions.get(d.id)))])
        self.assertEqual(self.server.keys, [])

    def test_gate_order_and_draft(self):
        _, pv = delivery._view(self.u)
        self.assertEqual(delivery.ready(self.u, pv), "")
        state.update("planner", phase="handoff", move={"id": "m"})
        self.assertEqual(delivery.ready(self.u, pv), "moving")
        pv.row.pane_dead = True
        self.assertEqual(delivery.ready(self.u, pv), "not running")
        pv.row.pane_dead = False
        state.update("planner", move=None)
        self.assertEqual(delivery.ready(self.u, pv), "refreshing")
        state.update("planner", phase="")
        self.server.screens[self.u.pane_id] = "Do you want to proceed?\n1. Yes\n2. No\n> typed"
        self.assertEqual(delivery.ready(self.u, delivery._view(self.u)[1]), "dialog open")
        self.server.screens[self.u.pane_id] = "esc to interrupt\n> typed"
        self.assertEqual(delivery.ready(self.u, delivery._view(self.u)[1]), "busy")
        self.server.screens[self.u.pane_id] = "> typed"
        self.assertEqual(delivery.ready(self.u, delivery._view(self.u)[1]), "draft in input")

    def test_queue_cap_and_flush_in_order(self):
        self.server.screens[self.u.pane_id] = "esc to interrupt"
        for i in range(20):
            self.assertEqual(delivery.send(self.ctx, "planner", str(i), queue=True)["result"], "queued")
        self.assertError("outbox_full", delivery.send, self.ctx, "planner", "overflow", queue=True)
        self.assertEqual(self.server.sent, [])
        self.server.screens[self.u.pane_id] = "> "
        self.assertEqual(delivery.flush_outbox("planner"), 20)
        self.assertEqual([t for _, t in self.server.sent], list(map(str, range(20))))
        self.assertEqual(state.get("planner")["outbox"], [])

    def test_queued_producer_yields_its_claim_to_an_answer_at_enqueue(self):
        d = self.answered()
        state.update("planner", outbox=[{"id": "head", "text": "earlier", "status": "pending"}])
        mutate = state.mutate
        delivered = []
        def during_enqueue(name, fn):
            if fn.__name__ == "enqueue":
                # The tick reaches the claim while the producer persists its queue row.
                delivered.extend(delivery.deliver_answers(name, [d]))
            return mutate(name, fn)
        with mock.patch.object(state, "mutate", side_effect=during_enqueue):
            result = delivery.send(self.ctx, "planner", "later", queue=True)
        self.assertEqual(result["result"], "queued")
        self.assertEqual(delivered, [d.id])
        self.assertEqual(self.server.sent, [(self.u.pane_id, decisions.answer_message(d))])
        self.assertEqual([m["text"] for m in state.get("planner")["outbox"]], ["earlier", "later"])
        self.assertEqual(delivery.deliver_answers("planner", [d]), [])

    def test_pending_answer_prevents_a_new_send_overtaking_it(self):
        d = self.answered()
        self.assertError("busy", delivery.send, self.ctx, "planner", "later")
        self.assertEqual(self.server.sent, [])
        self.assertEqual(delivery.deliver_answers("planner", [d]), [d.id])

    def test_answer_arriving_after_send_claim_still_has_priority(self):
        emit = delivery._emit
        answers = []
        def before_input(u, text, claimed):
            answers.append(self.answered())
            emit(u, text, claimed)
        with mock.patch.object(delivery, "_emit", side_effect=before_input):
            self.assertEqual(delivery.send(self.ctx, "planner", "later", queue=True)["result"], "queued")
        self.assertEqual(self.server.sent, [])
        self.assertFalse(state.get("planner").get("delivery_claim"))
        self.assertEqual(delivery.deliver_answers("planner", answers), [answers[0].id])
        self.assertEqual(state.get("planner")["outbox"][0]["text"], "later")

    def test_unknown_queue_head_does_not_block_or_replay_an_answer(self):
        state.update("planner", outbox=[{"id": "head", "text": "uncertain", "status": "delivery_unknown"}])
        d = self.answered()
        self.assertEqual(delivery.send(self.ctx, "planner", "later", queue=True)["result"], "queued")
        self.assertEqual(delivery.deliver_answers("planner", [d]), [d.id])
        self.assertEqual(delivery.flush_outbox("planner"), 0)
        self.assertEqual(delivery.deliver_answers("planner", [d]), [])
        self.assertEqual(self.server.sent, [(self.u.pane_id, decisions.answer_message(d))])
        self.assertEqual(state.get("planner")["outbox"][0]["status"], "delivery_unknown")

    def test_unconfirmed_submit_is_visible_and_never_replayed(self):
        d = self.answered()
        with mock.patch.object(self.rt, "submitted", return_value=False):
            self.assertEqual(delivery.deliver_answers("planner", [d]), [])
        self.assertFalse(decisions.get(d.id).delivered)
        self.assertEqual(self.server.keys, [])
        self.assertNotIn("Escape", [key for _, keys in self.server.keys for key in keys])
        self.assertEqual(decisions.get(d.id).status, "delivery_unknown")
        self.assertEqual(delivery.deliver_answers("planner", [d]), [])
        self.assertEqual(refresh._answers("planner", "hook_stop"), [])
        self.assertEqual(refresh._answers("planner", "hook_session_start"), [])
        self.assertEqual(len(self.server.sent), 1)
        state.update("planner", outbox=[{"id": "next", "text": "Unrelated queued prompt", "status": "pending"}])
        self.assertEqual(delivery.flush_outbox("planner"), 1)
        self.assertEqual([text for _, text in self.server.sent].count(decisions.answer_message(d)), 1)

    def test_accepted_answer_with_transport_failure_never_replays(self):
        d = self.answered()
        send = self.rt.send
        def lost_ack(*args):
            send(*args)
            raise errors.internal("native input acknowledgement lost")
        with mock.patch.object(self.rt, "send", side_effect=lost_ack), mock.patch.object(self.rt, "submitted", return_value=False):
            self.assertEqual(delivery.deliver_answers("planner", [d]), [])
        delivery.deliver_answers("planner", [d])
        self.assertEqual(len(self.server.sent), 1)
        self.assertEqual(decisions.get(d.id).status, "delivery_unknown")

    def test_unknown_batch_survives_unexpected_exception_and_stale_claim(self):
        ds = [self.answered(question=f"Choice {i}") for i in range(2)]
        send = self.rt.send
        def lost_ack(*args):
            send(*args)
            raise OSError("input acknowledgement lost")
        with mock.patch.object(self.rt, "send", side_effect=lost_ack), mock.patch.object(self.rt, "submitted", return_value=False):
            self.assertEqual(delivery.deliver_answers("planner", ds), [])
        self.clock.advance(121)
        self.assertTrue(all(decisions.get(d.id).status == "delivery_unknown" for d in ds))
        self.assertEqual(delivery.deliver_answers("planner", ds), [])
        self.assertEqual(len(self.server.sent), 1)
        # Simulate a crashed attempt separately: a persisted native claim is
        # already unknown even if the process never reached exception handling.
        crashed = self.answered(question="After a crash?")
        claimed = delivery.claim("planner")
        claimed["decisions"] = decisions._claim("planner", "send")
        self.clock.advance(121)
        self.assertEqual(decisions.pending_answers("planner"), [])
        self.assertEqual(refresh._answers("planner", "hook_stop"), [])
        self.assertEqual(delivery.deliver_answers("planner", [*ds, crashed]), [])
        self.assertEqual(len(self.server.sent), 1)

    def test_pre_input_gate_failure_stays_pending(self):
        d = self.answered()
        self.server.screens[self.u.pane_id] = "> unfinished draft"
        self.assertEqual(delivery.deliver_answers("planner", [d]), [])
        self.assertEqual(decisions.get(d.id).status, "answered")
        self.assertEqual(decisions.pending_answers("planner")[0].id, d.id)
        self.assertEqual(self.server.sent, [])
        self.server.screens[self.u.pane_id] = "> "
        self.assertEqual(delivery.deliver_answers("planner", [d]), [d.id])

    def test_operator_resolves_unknown_without_replaying_or_claiming_delivery(self):
        self.patch("tests.fakes.runtime.FakeRuntime.submitted", return_value=False)
        d = self.answered()
        with mock.patch.object(self.rt, "submitted", return_value=False):
            delivery.deliver_answers("planner", [d])
        args = argparse.Namespace(id=d.id, operator=True)
        self.assertError("operator_only", decisions.cmd_decisions_resolve, self.asker(), args)
        self.assertError("operator_flag_required", decisions.cmd_decisions_resolve, self.ctx,
                         argparse.Namespace(id=d.id, operator=False))
        self.assertError("decision_delivery_unknown", decisions.answer, self.ctx, d.id, accept=True, operator=True)
        self.assertError("decision_delivery_unknown", decisions.wait, d.id, 0)
        self.assertEqual(decisions.accept_all(self.ctx)["accepted"], [])
        self.assertIn("Check Terminal", decisions._public(decisions.get(d.id))["delivery_hint"])
        self.ctx.dry_run = True
        self.assertEqual(decisions.cmd_decisions_resolve(self.ctx, args)["decision"]["status"], "resolved")
        self.assertEqual(decisions.get(d.id).status, "delivery_unknown")
        self.ctx.dry_run = False
        resolved = decisions.cmd_decisions_resolve(self.ctx, args)["decision"]
        self.assertEqual(resolved["status"], "resolved")
        self.assertFalse(resolved["delivered"])
        self.clock.advance(10)
        self.assertEqual(decisions.cmd_decisions_resolve(self.ctx, args)["decision"]["resolved_at"], resolved["resolved_at"])
        self.assertEqual(delivery.deliver_answers("planner", [d]), [])
        self.assertEqual(len(self.server.sent), 1)
        self.assertError("already_answered", decisions.answer, self.ctx, d.id, accept=True, operator=True)
        opened = self.ask()
        self.assertError("decision_not_unknown", decisions.cmd_decisions_resolve, self.ctx,
                         argparse.Namespace(id=opened.id, operator=True))

    def test_resolve_fences_a_crashed_sender_and_moves_preserve_uncertainty(self):
        d = self.answered()
        claimed = delivery.claim("planner")
        claimed["decisions"] = decisions._claim("planner", "send")
        args = argparse.Namespace(id=d.id, operator=True)
        self.assertError("busy", decisions.cmd_decisions_resolve, self.ctx, args)
        self.clock.advance(121)
        ids = decisions.park("planner", "move-test")
        self.assertIn(d.id, ids)
        self.assertError("decision_delivery_unknown", decisions.answer, self.ctx, d.id, accept=True, operator=True)
        self.assertError("decision_delivery_unknown", decisions.wait, d.id, 0)
        self.assertIn("Check Terminal", decisions._public(decisions.get(d.id))["delivery_hint"])
        decisions.unpark(ids)
        self.assertEqual(decisions.get(d.id).status, "delivery_unknown")
        decisions.cmd_decisions_resolve(self.ctx, args)
        self.assertError("busy", delivery._emit, self.u, decisions.answer_message(d), claimed)
        self.assertEqual(self.server.sent, [])

    def test_submit_failure_not_queued_again(self):
        with mock.patch.object(self.rt, "submitted", return_value=False):
            self.assertError("not_submitted", delivery.send, self.ctx, "planner", "text", queue=True)
        self.assertFalse(state.get("planner").get("outbox"))

    def test_send_and_outbox_forgery(self):
        self.assertError("answer_forgery", delivery.send, self.ctx, "planner", "[ ANSWER x", queue=True)
        for empty in ("", "   \n"):
            self.assertError("bad_args", delivery.send, self.ctx, "planner", empty)
        self.assertEqual(self.server.sent, [])
        state.update("planner", outbox=[{"text": "[answer x"}])
        self.assertEqual(delivery.flush_outbox("planner"), 0)
        self.assertEqual(self.server.sent, [])

    def test_exact_once_across_hook_and_typed_channels(self):
        ds = [self.answered(question=f"Q{i}") for i in range(3)]
        barrier = threading.Barrier(3)
        def typed():
            barrier.wait()
            return delivery.deliver_answers("planner", ds)
        def stop():
            barrier.wait()
            return refresh.on_stop("planner", {})
        def start():
            barrier.wait()
            return refresh.on_session_start("planner", {})
        with concurrent.futures.ThreadPoolExecutor(max_workers=3) as pool:
            results = [f.result() for f in [pool.submit(typed), pool.submit(stop), pool.submit(start)]]
        text = "\n".join([t for _, t in self.server.sent] + [json.dumps(r) for r in results if isinstance(r, dict)])
        for d in ds:
            self.assertEqual(text.count(f"[answer {d.id}]"), 1)
            self.assertTrue(decisions.get(d.id).delivered)

    def test_claim_reverts_without_overwriting_other_state(self):
        claimed = delivery.claim("planner")
        self.assertError("busy", delivery.claim, "planner")
        state.update("planner", custom="keep")
        delivery.revert("planner", claimed)
        self.assertEqual(state.get("planner")["custom"], "keep")
        self.assertFalse(state.get("planner").get("delivery_claim"))

    def test_dialog_read_keeps_bounded_terminal_output_separate_from_dialog(self):
        screen = "x" * 5000 + "\nDo you want to proceed?\n1. Yes\n2. No"
        self.server.screens[self.u.pane_id] = screen
        expected = self.rt.blocked(delivery._view(self.u)[1], {})
        result = delivery.cmd_dialog(self.ctx, argparse.Namespace(target="planner", choose=None))
        self.assertEqual(result["screen_tail"], screen[-4000:])
        self.assertEqual(result["blocked"], expected.to_json())
        self.server.screens[self.u.pane_id] = "> "
        cleared = delivery.cmd_dialog(self.ctx, argparse.Namespace(target="planner", choose=None))
        self.assertIsNone(cleared['blocked'])
        self.assertIsNone(cleared['screen_tail'])

    def test_dialog_stale_and_success_confirm_once(self):
        self.server.screens[self.u.pane_id] = "Do you want to proceed?\n1. Yes\n2. No"
        blocked = self.rt.blocked(delivery._view(self.u)[1], {})
        args = argparse.Namespace(target="planner", choose=1, fingerprint="old", operator=True)
        self.assertError("dialog_changed", delivery.cmd_dialog, self.ctx, args)
        args.fingerprint = blocked.fingerprint
        def choose(pane, key):
            self.assertEqual(key, "Enter")
            self.server.screens[pane] = "> "
        with mock.patch.object(self.server, "send_key", side_effect=choose) as keys:
            self.assertEqual(delivery.cmd_dialog(self.ctx, args)["result"], "chosen")
            state.update("planner", session_id="assigned-after-first-input")
            self.assertEqual(delivery.cmd_dialog(self.ctx, args)["result"], "chosen")
            self.assertEqual(keys.call_count, 1)
        args.choose = 2
        self.assertError("dialog_closed", delivery.cmd_dialog, self.ctx, args)

    def test_confirmed_receipt_does_not_prevent_a_new_live_presentation(self):
        frame = "Do you want to proceed?\n1. Yes\n2. No"
        self.server.screens[self.u.pane_id] = frame
        blocked = self.rt.blocked(delivery._view(self.u)[1], {})
        args = argparse.Namespace(target="planner", choose=1, fingerprint=blocked.fingerprint, operator=True)
        with mock.patch.object(self.server, "send_key") as keys:
            keys.side_effect = lambda *a: self.server.screens.update({self.u.pane_id: "> "})
            delivery.cmd_dialog(self.ctx, args)
            self.server.screens[self.u.pane_id] = frame
            delivery.cmd_dialog(self.ctx, args)
            self.assertEqual(keys.call_count, 2)

    def test_dialog_closed_elsewhere_never_types(self):
        self.server.screens[self.u.pane_id] = "> "
        args = argparse.Namespace(target="planner", choose=1, fingerprint="old", operator=True)
        with mock.patch.object(self.server, "send_key") as keys, mock.patch.object(self.server, "send_text") as text:
            self.assertError("dialog_closed", delivery.cmd_dialog, self.ctx, args)
            keys.assert_not_called(); text.assert_not_called()

    def test_dialog_disappears_during_navigation_never_confirms(self):
        self.server.screens[self.u.pane_id] = "Do you want to proceed?\n1. Yes\n2. No"
        blocked = self.rt.blocked(delivery._view(self.u)[1], {})
        args = argparse.Namespace(target="planner", choose=2, fingerprint=blocked.fingerprint, operator=True)
        with mock.patch.object(self.rt, "dialog_key", return_value="Down"), mock.patch.object(self.server, "send_key") as keys:
            keys.side_effect = lambda *a: self.server.screens.update({self.u.pane_id: "> "})
            self.assertError("dialog_closed", delivery.cmd_dialog, self.ctx, args)
            keys.assert_called_once_with(self.u.pane_id, "Down")

    def test_dialog_unconfirmed_is_specific_and_retry_never_reenters(self):
        self.server.screens[self.u.pane_id] = "Do you want to proceed?\n1. Yes\n2. No"
        blocked = self.rt.blocked(delivery._view(self.u)[1], {})
        args = argparse.Namespace(target="planner", choose=1, fingerprint=blocked.fingerprint, operator=True)
        with mock.patch.object(self.server, "send_key") as keys, mock.patch("airship.util.monotonic", side_effect=range(100)):
            self.assertError("dialog_unconfirmed", delivery.cmd_dialog, self.ctx, args)
            self.assertError("dialog_unconfirmed", delivery.cmd_dialog, self.ctx, args)
            keys.assert_called_once_with(self.u.pane_id, "Enter")


class TestLateAnswers(InboxCase):
    def setUp(self):
        super().setUp()
        self.confirmation = mock.patch.object(self.rt, "submitted", return_value=False)
        self.confirmed = self.confirmation.start()
        self.addCleanup(self.confirmation.stop)

    def uncertain(self):
        d = self.ask()
        result = decisions.answer(self.ctx, d.id, text="  answer λ\nsecond line", operator=True)
        self.assertEqual(result["delivery"], "unconfirmed")
        self.assertFalse(result["decision"]["delivery_pending"])
        self.assertIn("Terminal", result["decision"]["delivery_hint"])
        self.assertFalse(decisions.get(d.id).delivered)
        return decisions.get(d.id)

    def test_late_signal_reconciles_in_both_tick_modes(self):
        for fast in (True, False):
            with self.subTest(fast=fast):
                self.confirmed.return_value = False
                d = self.uncertain()
                before = list(self.server.sent)
                self.confirmed.return_value = True
                tick.tick(self.ctx, fast=fast)
                self.assertTrue(decisions.get(d.id).delivered)
                self.assertEqual(self.server.sent, before)
                self.assertEqual(decisions.get(d.id).status, "answered")
                self.assertIsNone(decisions.get(d.id).delivery_error)

    def test_status_removes_reconciled_attention_card(self):
        d = self.uncertain()
        self.confirmed.return_value = True
        self.patch("airship.host.server.status", return_value={})
        frame = status.host_status(self.ctx)
        self.assertNotIn(d.id, [row["id"] for row in frame["decisions"]])
        self.assertTrue(decisions.get(d.id).delivered)
        self.assertIsNone(decisions._public(decisions.get(d.id))["delivery_hint"])
        self.assertEqual(len(self.server.sent), 1)

    def test_late_exact_submit_hook_confirms_without_adapter_signal(self):
        d = self.uncertain()
        with mock.patch.dict(os.environ, AIRSHIP_UNIT="planner"):
            hooks.handle("fake", "UserPromptSubmit", {"session_id": "sid", "prompt": decisions.answer_message(d)})
        self.assertTrue(decisions.get(d.id).delivered)
        self.assertEqual(len(self.server.sent), 1)
        self.assertEqual(self.server.keys, [])

    def test_other_hook_prompt_cannot_confirm_old_answer(self):
        d = self.uncertain()
        with mock.patch.dict(os.environ, AIRSHIP_UNIT="planner"):
            hooks.handle("fake", "UserPromptSubmit", {"session_id": "sid", "prompt": "An unrelated question"})
        self.confirmed.return_value = True
        self.assertEqual(delivery._reconcile_answers("planner"), [])
        self.assertFalse(decisions.get(d.id).delivered)

    def test_later_native_input_cannot_lend_its_confirmation(self):
        d = self.uncertain()
        original = self.rt.send
        def send(*args):
            original(*args)
            self.confirmed.return_value = True
        with mock.patch.object(self.rt, "send", side_effect=send):
            delivery.send(self.ctx, "planner", "Unrelated input")
        self.assertEqual(delivery._reconcile_answers("planner"), [])
        self.assertFalse(decisions.get(d.id).delivered)
        self.assertEqual(len(self.server.sent), 2)

    def test_changed_unit_or_session_never_confirms(self):
        for key, value in (("pane_pid", 999), ("pane_id", "%999"), ("socket", "other"),
                           ("started", 9999), ("launch_id", "replacement"), ("session_id", "other"), ("runtime", "other")):
            with self.subTest(key=key):
                self.confirmed.return_value = False
                d = self.uncertain()
                original = state.get("planner").get(key)
                state.update("planner", **{key: value})
                self.confirmed.return_value = True
                self.assertEqual(delivery._reconcile_answers("planner", prompt=decisions.answer_message(d)), [])
                self.assertFalse(decisions.get(d.id).delivered)
                state.update("planner", **{key: original})
                # Close without delivery so later cases do not hit the open cap.
                decisions.cmd_decisions_resolve(self.ctx, argparse.Namespace(id=d.id, operator=True))

    def test_exact_late_transcript_user_event_confirms_after_later_input(self):
        path = Path(self.temp.name) / "native.jsonl"
        path.touch()
        self.patch("tests.fakes.runtime.FakeRuntime.transcript", return_value=str(path))
        d = self.uncertain()
        # Lose eligibility for the old adapter signal without confirming it.
        state.update("planner", input_attempt={"token": "later"})
        self.confirmed.return_value = True
        delivery.send(self.ctx, "planner", "Later input")
        self.confirmed.return_value = False
        for kind, text, ts in (("assistant", decisions.answer_message(d), self.clock.time()),
                               ("user", decisions.answer_message(d) + " ", self.clock.time()),
                               ("user", decisions.answer_message(d), self.clock.time() - 100)):
            store.append_jsonl(path, {"type": kind, "timestamp": ts, "message": {"content": text}})
        self.assertEqual(delivery._reconcile_answers("planner"), [])
        # A partial receipt cannot confirm until the complete JSONL record lands.
        record = json.dumps({"type": "user", "timestamp": self.clock.time(),
                             "message": {"content": decisions.answer_message(d)}}, ensure_ascii=False)
        with path.open("a") as stream:
            stream.write(record)
        self.assertEqual(delivery._reconcile_answers("planner"), [])
        with path.open("a") as stream:
            stream.write("\n")
        self.assertEqual(delivery._reconcile_answers("planner"), [d.id])
        self.assertEqual(len(self.server.sent), 2)

    def test_batch_hook_requires_exact_whole_message_and_resolved_stays_closed(self):
        ds = [self.answered(question=f"Choice {i}?") for i in range(2)]
        delivery.deliver_answers("planner", ds)
        self.assertEqual(delivery._reconcile_answers("planner", prompt=decisions.answer_message(ds[0])), [])
        decisions.cmd_decisions_resolve(self.ctx, argparse.Namespace(id=ds[0].id, operator=True))
        text = self.server.sent[0][1]
        self.assertEqual(delivery._reconcile_answers("planner", prompt=text), [ds[1].id])
        self.assertEqual(decisions.get(ds[0].id).status, "resolved")
        self.assertFalse(decisions.get(ds[0].id).delivered)
        self.assertEqual(len(self.server.sent), 1)

    def test_missing_evidence_stays_fenced_and_grace_has_no_recovery_hint(self):
        d = self.answered()
        claimed = delivery.claim("planner")
        claimed["decisions"] = decisions._claim("planner", "send")
        delivery._record_answer_attempt(self.u, state.get("planner"), decisions.answer_message(d), claimed, self.clock.time())
        pending = decisions._public(decisions.get(d.id))
        self.assertTrue(pending["delivery_pending"])
        self.assertIsNone(pending["delivery_hint"])
        delivery._release("planner", claimed)
        self.clock.advance(11)
        self.assertEqual(delivery._reconcile_answers("planner"), [])
        self.assertIn("Terminal", decisions._public(decisions.get(d.id))["delivery_hint"])
        self.assertError("decision_delivery_unknown", decisions.answer, self.ctx, d.id, accept=True, operator=True)
        self.assertError("decision_delivery_unknown", decisions.wait, d.id, 0)
        self.assertEqual(delivery.deliver_answers("planner", [d]), [])
        self.assertEqual(refresh._answers("planner", "hook_stop"), [])
        self.assertEqual(self.server.sent, [])


class TestModels(InboxCase):
    def test_parse_formats_and_range(self):
        for value in ("140k", "140000", "70%", "0.7", .7):
            self.assertEqual(models.parse_ctx_limit(value, 200000), 140000)
        for value in ("49k", "201k", "no", True):
            self.assertError("invalid_ctx_limit", models.parse_ctx_limit, value, 200000)
        self.assertError("invalid_ctx_limit", models.parse_ctx_limit, "70%")

    def test_per_field_precedence_and_sources(self):
        self.cfg.raw.update(models={"fake": {"default": {"model": "stub-small", "effort": "low"},
                                                   "orchestrator": {"effort": "high"}}},
                            hosts={"local": {"models": {"fake": {"orchestrator": {"model": "stub-large"}}}}})
        result = models.resolve(self.ctx, "orchestrator", "fake", {})
        self.assertEqual((result["model"], result["effort"], result["ctx_limit"]), ("stub-large", "high", 700000))
        self.assertIn("hosts.local", result["sources"]["model"])
        self.fw.tiers.levels["custom"] = TierLevel(name="custom", effort={"fake": "low"})
        self.cfg.raw["tiers"] = {"custom": {"fake": {"model": "stub-small"}}}
        result = models.resolve(self.ctx, "orchestrator", "fake", {"tier": "custom", "effort": "medium"})
        self.assertEqual((result["model"], result["effort"]), ("stub-small", "medium"))
        self.assertEqual(result["sources"]["model"], "tier:custom")

    def test_recorded_state_sticks_and_env_context_wins(self):
        flags = {"state": {"model": "stub-small", "effort": "low", "ctx_limit": 100000}}
        self.cfg.raw["models"] = {"fake": {"default": {"model": "stub-large"}}}
        result = models.resolve(self.ctx, "agent", "fake", flags)
        self.assertEqual((result["model"], result["ctx_limit"]), ("stub-small", 100000))
        with mock.patch.dict(os.environ, {"AIRSHIP_CTX_LIMIT": "120k"}):
            self.assertEqual(models.resolve(self.ctx, "agent", "fake", flags)["ctx_limit"], 120000)
            self.assertEqual(models.resolve(self.ctx, "agent", "fake", {**flags, "ctx_limit": "130k"})["ctx_limit"], 130000)

    def test_effort_unknown_model_not_substituted(self):
        self.assertError("invalid_effort", models.validate_effort, self.ctx, "fake", "stub-small", "max")
        result = models.resolve(self.ctx, "agent", "fake", {"model": "unlisted", "effort": "unknown"})
        self.assertEqual(result["model"], "unlisted")
        self.assertEqual(self.ctx.warnings[-1]["code"], "model_unverified")

    def test_compact_max_window_reserve(self):
        self.rt.models = [ModelInfo(id="sized", window=400000, max_window=400000, compact_pct=.9)]
        self.rt.caps = RuntimeCaps(True, True, "compact", True, True, "native")
        self.assertIsNone(models.resolve(self.ctx, "agent", "fake", {"model": "sized"})["ctx_limit"])
        self.assertError("invalid_ctx_limit", models.resolve, self.ctx, "agent", "fake", {"model": "sized", "ctx_limit": "350k"})
        self.assertEqual(models.resolve(self.ctx, "agent", "fake", {"model": "sized", "ctx_limit": "330k"})["ctx_limit"], 330000)

    def test_configured_roster_merges_without_duplicates(self):
        self.cfg.raw["models"] = {"fake": {"extra": ["extra", "stub-small"], "default": {"model": "unlisted"}, "windows": {"extra": 500000}}}
        result = models.roster(self.ctx, "fake")
        self.assertEqual(len({m.id for m in result}), len(result))
        self.assertEqual(next(m for m in result if m.id == "extra").window, 500000)


class TestPermissions(InboxCase):
    def test_effective_mode_never_looser(self):
        self.assertEqual(permissions.effective_mode(HostConfig("local"), None), "ask")
        self.assertEqual(permissions.effective_mode("unattended", "ask"), "ask")
        self.assertError("permissions_exceed_host", permissions.effective_mode, "ask", "auto")
        self.assertEqual(permissions.confirm_phrase("auto", "local"), "auto local")

    def test_apply_defaults_and_in_place_skip(self):
        adopted = copy.copy(self.u)
        adopted.name, adopted.in_place = "adopted", True
        self.u.permission = "unattended"
        result = permissions.plan_apply([self.u, adopted], "unattended", "ask", None)
        self.assertEqual(result, {"apply": "idle", "will_restart": ["planner"], "unchanged": [], "skipped": ["adopted"]})
        self.assertEqual(permissions.plan_apply([], "ask", "auto", None)["apply"], "next-restart")
        self.assertEqual(permissions.plan_apply([], "auto", "ask", "next-restart")["apply"], "next-restart")

    def test_revert_clears_stale_pending_and_unsupported_modes_are_flagged(self):
        # A unit slated for unattended is cleared, not "unchanged", when the host returns to ask.
        self.u.permission = "ask"
        state.update("planner", pending={"permissions": "unattended", "apply": "idle"})
        doc = {**self.u.to_json(), "permissions": {"mode": "ask", "pending": "unattended"}}
        plan = permissions.plan_apply([doc], "unattended", "ask", "idle")
        self.assertEqual((plan["cleared"], plan["unchanged"], plan["will_restart"]), (["planner"], [], []))
        self.assertNotIn("degraded", plan)
        with mock.patch("airship.core.permissions._unsupported", return_value=None):
            applied = permissions._apply_pending(self.ctx, [self.u], "unattended", "ask", "idle")
        self.assertEqual((applied["cleared"], applied["unchanged"]), (["planner"], []))
        self.assertIsNone((state.get("planner").get("pending") or {}).get("permissions"))
        # Planning a mode the unit's runtime cannot honour says so instead of promising it.
        with mock.patch("airship.core.permissions._unsupported", return_value="installed CLI does not support auto permissions"):
            plan = permissions.plan_apply([self.u], "ask", "auto", None)
        self.assertEqual(plan["will_restart"], ["planner"])
        self.assertEqual(plan["degraded"], [{"unit": "planner", "fallback": "ask", "reason": "installed CLI does not support auto permissions"}])
        self.assertIn("auto is not supported", plan["warning"])

    def test_confirmation_precedes_mutation_and_unit_guard(self):
        self.assertError("confirmation_required", permissions.change, self.ctx, "local", "unattended", None, None)
        self.assertFalse(paths.config_file().exists())
        self.assertError("confirmation_required", permissions.change, self.ctx, "local", "unattended", "unattended wrong", None)
        self.ctx.set("caller", self.asker().caller)
        self.assertError("operator_only", permissions.change, self.ctx, "local", "ask", None, None)

    def test_change_records_pending_audit_and_push(self):
        with mock.patch.object(config, "cmd_config_push", return_value={}) as push:
            result = permissions.change(self.ctx, "local", "unattended", "unattended local", None)
        self.assertFalse(result["policy_stale"])
        self.assertEqual(config.load().raw["hosts"]["local"]["permissions"]["previous"], "ask")
        self.assertEqual(state.get("planner")["pending"]["apply"], "next-restart")
        push.assert_called_once()
        self.assertEqual(store.read_jsonl(paths.audit_file())[-1]["result"], "ok")

    def test_dry_plan_needs_no_phrase_and_changes_nothing(self):
        self.ctx.dry_run = True
        result = permissions.change(self.ctx, "local", "auto", None, None)
        self.assertEqual(result["affected_units"], ["planner"])
        self.assertFalse(paths.config_file().exists())
        self.assertFalse(state.get("planner").get("pending"))

    def test_push_failure_partial_keeps_new_controller_policy(self):
        with mock.patch.object(config, "cmd_config_push", side_effect=errors.unreachable("down")):
            e = self.assertError("partial", permissions.change, self.ctx, "local", "auto", "auto local", None)
        self.assertTrue(e.data["policy_stale"])
        self.assertEqual(config.load().raw["hosts"]["local"]["permissions"]["mode"], "auto")

    def test_drift(self):
        self.assertEqual(permissions.drift(self.cfg, {"id": "local", "permissions": {"mode": "ask"}}), [])
        self.assertEqual(permissions.drift(self.cfg, {"id": "local", "permissions": {"mode": "auto"}}), ["permissions"])


class TestHooksRefresh(InboxCase):
    def test_hook_inert_on_mismatch_and_malformed(self):
        with mock.patch.dict(os.environ, {"AIRSHIP_UNIT": "planner"}):
            self.assertIsNone(hooks.handle("fake", "UserPromptSubmit", {"session_id": "wrong"}))
            self.assertIsNone(hooks.handle("fake", "Stop", []))
        self.assertEqual(state.get("planner")["state"], "idle")

    def test_hook_prompt_notification_failure_and_end_clear(self):
        with mock.patch.dict(os.environ, {"AIRSHIP_UNIT": "planner"}):
            payload = {"session_id": "sid"}
            hooks.handle("fake", "UserPromptSubmit", payload)
            self.assertEqual(state.get("planner")["submitted_at"], util.now_f())
            hooks.handle("fake", "Notification", {**payload, "notification_type": "permission_prompt", "message": "Allow?"})
            self.assertEqual(state.get("planner")["state"], "waiting")
            hooks.handle("fake", "Notification", {**payload, "notification_type": "permission_prompt", "message": "Allow?"})
            self.assertEqual(len(notify._recent()), 1)
            hooks.handle("fake", "Notification", {**payload, "notification_type": "idle_prompt"})
            self.assertIsNone(state.get("planner")["blocked"])
            hooks.handle("fake", "StopFailure", {**payload, "error": "failed"})
            self.assertEqual(state.get("planner")["last_error"], "failed")
            hooks.handle("fake", "SessionEnd", {**payload, "reason": "clear"})
            self.assertEqual(state.get("planner")["state"], "idle")
            hooks.handle("fake", "SessionEnd", payload)
            self.assertEqual(state.get("planner")["state"], "stopped")

    def test_stop_answers_beat_refresh(self):
        d = self.answered()
        state.update("planner", ctx_tokens=190000)
        result = refresh.on_stop("planner", {})
        self.assertEqual(result["decision"], "block")
        self.assertIn(decisions.answer_message(d), result["reason"])
        self.assertEqual(state.get("planner")["phase"], "")
        self.assertEqual(decisions.get(d.id).delivered_via, "hook_stop")

    def test_session_start_injects_verbatim_and_fresh_identity(self):
        d = self.answered()
        store.write_text(paths.unit_dir("planner") / "handoff.md", "Keep this handoff")
        state.update("planner", phase="clearing")
        result = refresh.on_session_start("planner", {"session_id": "new", "source": "clear"})
        self.assertIn("Keep this handoff", result["additionalContext"])
        self.assertIn(decisions.answer_message(d), result["additionalContext"])
        self.assertEqual(state.get("planner")["session_id"], "new")
        self.assertEqual(decisions.get(d.id).delivered_via, "hook_session_start")
        self.assertEqual(state.get("planner")["phase"], "")

    def test_refresh_retry_and_cooldown(self):
        state.update("planner", ctx_tokens=150000)
        self.assertEqual(refresh.on_stop("planner", {})["decision"], "block")
        self.assertEqual(state.get("planner")["phase"], "handoff")
        for tries in (1, 2):
            self.assertEqual(refresh.on_stop("planner", {})["decision"], "block")
            self.assertEqual(state.get("planner")["tries"], tries)
        self.assertIsNone(refresh.on_stop("planner", {}))
        self.assertEqual(state.get("planner")["phase"], "")
        self.assertIsNone(refresh.on_stop("planner", {}))
        self.assertGreater(state.get("planner")["cooldown_until"], util.now())

    def test_fresh_handoff_spawns_only_once(self):
        state.update("planner", phase="handoff", handoff_at=util.now())
        file = paths.unit_dir("planner") / "handoff.md"
        store.write_text(file, "fresh")
        os.utime(file, (util.now(), util.now()))
        with mock.patch.object(util, "spawn_detached") as spawn:
            refresh.on_stop("planner", {})
            refresh.on_stop("planner", {})
        spawn.assert_called_once()
        self.assertEqual(state.get("planner")["phase"], "clearing")

    def test_clear_watcher_gate_timeout_and_move(self):
        state.update("planner", phase="clearing")
        self.fw.refresh.clear_timeout_s = 6
        self.server.screens[self.u.pane_id] = "> draft"
        result = refresh.clear_watch("planner")
        self.assertEqual(result["result"], "gave_up")
        self.assertEqual(self.server.sent, [])
        state.update("planner", phase="clearing", move={"id": "m"})
        self.assertEqual(refresh.clear_watch("planner")["reason"], "moving")
        self.assertEqual(state.get("planner")["phase"], "")

    def test_clear_watcher_success_native_start_before_resume(self):
        state.update("planner", phase="clearing")
        original = self.rt.send
        def send(server, pane, text):
            original(server, pane, text)
            if text == "/clear":
                refresh.on_session_start("planner", {"source": "clear", "session_id": "new"})
        with mock.patch.object(self.rt, "send", side_effect=send):
            result = refresh.clear_watch("planner")
        self.assertEqual(result["result"], "refreshed")
        self.assertEqual([t for _, t in self.server.sent], ["/clear", refresh.BUILTIN_RESUME])
        self.assertEqual(refresh.clear_watch("planner")["result"], "skipped")

    def test_clear_not_observed_does_not_resume(self):
        state.update("planner", phase="clearing")
        result = refresh.clear_watch("planner")
        self.assertEqual(result["result"], "gave_up")
        self.assertEqual([t for _, t in self.server.sent], ["/clear"])
        self.assertEqual(state.get("planner")["cooldown_until"], util.now() + 600)

    def test_busy_probe_failure_and_own_tree(self):
        self.fw.refresh.busy_probe = {"exec": "probe.py", "timeout_s": 2}
        with mock.patch("airship.framework.exec.call", side_effect=errors.internal("bad")):
            self.assertEqual(refresh.busy("planner"), "busy probe failed")
        with mock.patch("airship.framework.exec.call", return_value={"busy": True, "reason": "transaction"}) as call:
            self.assertEqual(refresh.busy("planner"), "transaction")
            self.assertEqual(call.call_args.args[3]["process_tree"], [])

    def test_refresh_request_waits_when_busy_and_compact_queues(self):
        self.server.screens[self.u.pane_id] = "esc to interrupt"
        result = refresh.request(self.ctx, "planner")
        self.assertEqual(result["result"], "requested")
        self.assertTrue(state.get("planner")["refresh"])
        self.rt.caps = RuntimeCaps(False, False, "compact", True, True, "native")
        with mock.patch.object(self.rt, "refresh_text", return_value="/compact"):
            self.assertEqual(refresh.request(self.ctx, "planner", queue=True)["result"], "queued")
        self.assertEqual(state.get("planner")["outbox"][0]["text"], "/compact")


class TestTick(InboxCase):
    def test_fast_answers_even_auto_off(self):
        d = self.answered()
        state.update("planner", auto=False)
        result = tick.tick(self.ctx, fast=True)
        self.assertEqual(result[0]["step"], "answers")
        self.assertEqual(result[0]["ids"], [d.id])
        self.assertEqual(decisions.get(d.id).delivered_via, "tick")

    def test_restart_grace_limit_and_skip_fences(self):
        self.server.rows[self.u.pane_id].pane_dead = True
        self.cfg.raw["tick"] = {"restart_after_minutes": 1, "max_restarts": 1}
        with mock.patch("airship.core.units.restart", return_value={}) as restart:
            self.assertEqual(tick.tick(self.ctx)[0]["result"], "waiting")
            self.clock.advance(61)
            self.assertEqual(tick.tick(self.ctx)[0]["result"], "restarted")
            restart.assert_called_once()
            self.assertEqual(tick.tick(self.ctx)[0]["result"], "giveup")
            self.assertEqual(tick.tick(self.ctx)[0]["result"], "giveup")
        self.assertEqual(sum(e["type"] == "restart_giveup" for e in notify._recent()), 1)
        state.update("planner", move={"id": "m"})
        self.assertEqual(tick.tick(self.ctx)[0]["result"], "moving")
        state.update("planner", move=None, phase="handoff")
        self.assertEqual(tick.tick(self.ctx)[0]["result"], "refreshing")

    def test_dry_run_leaves_decisions_and_state(self):
        d = self.answered()
        before = state.get("planner")
        result = tick.tick(self.ctx, fast=True, dry=True)
        self.assertEqual(result[0]["result"], "planned")
        self.assertEqual(state.get("planner"), before)
        self.assertFalse(decisions.get(d.id).delivered)
        self.assertEqual(self.server.sent, [])

    def test_nonblocking_tick_lock(self):
        path = paths.state_dir() / "tick.lock"
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            self.assertEqual(tick.tick(self.ctx), [{"step": "skip", "result": "locked"}])

    def test_pending_idle_applies_but_draft_blocks(self):
        state.update("planner", pending={"apply": "idle", "model": "new"})
        with mock.patch("airship.core.units.restart", return_value={}) as restart:
            self.server.screens[self.u.pane_id] = "> draft"
            tick.tick(self.ctx, fast=True)
            restart.assert_not_called()
            self.server.screens[self.u.pane_id] = "> "
            self.assertEqual(tick.tick(self.ctx, fast=True)[0]["step"], "apply")
            restart.assert_called_once()

    def test_framework_gap_one_send_and_forgery_failure(self):
        self.fw.ticks.checks = [TickCheck("a", "a.py", applies_to="*"), TickCheck("b", "b.py", applies_to="*")]
        response = {"actions": [{"unit": "planner", "kind": "send", "text": "Continue"}]}
        with mock.patch("airship.framework.exec.call", return_value=response):
            tick.tick(self.ctx)
            self.assertEqual(len(self.server.sent), 1)
            self.clock.advance(601)
            tick.tick(self.ctx)
            self.assertEqual(len(self.server.sent), 1)
        self.clock.advance(1201)
        response["actions"][0]["text"] = "[answer fake]"
        with mock.patch("airship.framework.exec.call", return_value=response):
            result = tick.tick(self.ctx)
        self.assertTrue(any(a.get("result") == "failed" for a in result))
        self.assertEqual(len(self.server.sent), 1)
        self.assertEqual(sum(e["type"] == "framework_error" for e in notify._recent()), 2)

    def test_framework_error_does_not_block_answers(self):
        self.fw.ticks.checks = [TickCheck("broken", "bad.py", applies_to="*")]
        with mock.patch("airship.framework.exec.call", side_effect=RuntimeError("failed")):
            tick.tick(self.ctx)
            d = self.answered()
            tick.tick(self.ctx, fast=True)
        self.assertTrue(decisions.get(d.id).delivered)


class TestNotify(InboxCase):
    def test_dedupe_clear_monotonic_seq(self):
        first = notify.emit("blocked", "Title", "Body", unit="planner", fingerprint="fp")
        self.assertIsNone(notify.emit("blocked", "Title", "Body", unit="planner", fingerprint="fp"))
        notify._clear("blocked:planner:")
        second = notify.emit("blocked", "Title", "Body", unit="planner", fingerprint="fp")
        self.assertEqual((first["seq"], second["seq"]), (1, 2))
        self.assertEqual(second["level"], "urgent")

    def test_concurrent_event_dedupe(self):
        with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
            results = list(pool.map(lambda _: notify.emit("decision", "Title", "Body", fingerprint="d"), range(20)))
        self.assertEqual(sum(r is not None for r in results), 1)
        self.assertEqual(len(notify._recent()), 1)

    def test_quiet_suppresses_external_channels(self):
        with mock.patch.object(notify, "_desktop") as desktop, mock.patch.object(notify, "_command") as command:
            notify.emit("restarted", "Title", "Body", unit="planner", fingerprint="1")
        desktop.assert_not_called()
        command.assert_not_called()

    def test_app_seen_and_retention(self):
        notify._app_seen()
        self.assertTrue(notify._app_recent())
        notify.emit("decision", "Title", "Body", fingerprint="1")
        self.clock.advance(8 * 86400)
        self.assertFalse(notify._app_recent())
        self.assertEqual(notify._prune(), {"events_dropped": 1, "keys_dropped": 1})
        self.assertEqual(notify._recent(), [])


class TestIntegrationEdges(InboxCase):
    def test_stale_permission_snapshot_cannot_loosen_without_confirmation(self):
        self.cfg.raw.setdefault("hosts", {}).setdefault("local", {})["permissions"] = {"mode": "unattended"}
        config.save(config.Config(raw={"self": "local", "hosts": {"local": {"permissions": {"mode": "ask"}}}}))
        with mock.patch.object(config, "cmd_config_push", return_value={}):
            self.assertError("busy", permissions.change, self.ctx, "local", "auto", None, None)
        self.assertEqual(config.load().raw["hosts"]["local"]["permissions"]["mode"], "ask")

    def test_hook_handler_returns_native_stdout_and_malformed_is_inert(self):
        import io
        args = argparse.Namespace(runtime="fake", event="SessionStart")
        self.ctx.stdin = io.BytesIO(b'{"session_id":"sid"}')
        with mock.patch.dict(os.environ, {"AIRSHIP_UNIT": "planner"}):
            result = hooks.cmd_hook(self.ctx, args)
        self.assertIn("additionalContext", json.loads(result["stdout"]))
        self.ctx.stdin = io.BytesIO(b'{not json')
        self.assertEqual(hooks.cmd_hook(self.ctx, args)["stdout"], "")

    def test_worker_cannot_change_policy_or_models(self):
        store.write_json(paths.host_file(), {"controller": "other"})
        self.assertError("not_controller", permissions.change, self.ctx, "local", "auto", "auto local", None)
        self.assertError("not_controller", models._save_changes, self.ctx, {"models.fake.default.model": None}, None)
        self.assertFalse(paths.config_file().exists())

    def test_pending_none_does_not_break_permission_change(self):
        state.update("planner", pending=None)
        with mock.patch.object(config, "cmd_config_push", return_value={}):
            permissions.change(self.ctx, "local", "auto", "auto local", "idle")
        self.assertEqual(state.get("planner")["pending"], {"permissions": "auto", "apply": "idle"})
        self.assertEqual(self.ctx.host.mode, "auto")

    def test_permission_now_pushes_before_restart(self):
        order = []
        with mock.patch.object(config, "cmd_config_push", side_effect=lambda *a: order.append("push")), \
             mock.patch("airship.core.units.restart", side_effect=lambda *a: order.append(self.ctx.host.mode)):
            permissions.change(self.ctx, "local", "auto", "auto local", "now")
        self.assertEqual(order, ["push", "auto"])

    def test_framework_custom_refresh_template_handoff_variable(self):
        file = Path(self.temp.name) / "request.md"
        file.write_text("Write to {{unit.handoff_path}} at {{k}}K.")
        self.fw.refresh.request = str(file)
        state.update("planner", ctx_tokens=150000)
        result = refresh.on_stop("planner", {})
        self.assertIn(str(paths.unit_dir("planner") / "handoff.md"), result["reason"])
        self.assertIn("150K", result["reason"])

    def test_manual_refresh_sets_phase_before_fast_hook(self):
        original = self.rt.send
        def send(server, pane, text):
            self.assertEqual(state.get("planner")["phase"], "handoff")
            original(server, pane, text)
        with mock.patch.object(self.rt, "send", side_effect=send):
            self.assertEqual(refresh.request(self.ctx, "planner")["result"], "sent")

    def test_runtime_generic_effort_validation_for_unknown_model(self):
        with mock.patch.object(self.rt, "efforts", return_value=["low", "high"]):
            self.assertError("invalid_effort", models.resolve, self.ctx, "agent", "fake", {"model": "unknown", "effort": "max"})
            self.assertEqual(models.resolve(self.ctx, "agent", "fake", {"model": "unknown", "effort": "low"})["model"], "unknown")

    def test_model_write_commands_use_documented_keys(self):
        self.patch("airship.runtimes.names", return_value=["fake"])
        with mock.patch.object(models, "_save_changes") as save:
            models.cmd_models_use(self.ctx, argparse.Namespace(runtime="fake", model="stub-small", effort="low", role="agent", tier=None, host="local"))
            self.assertEqual(save.call_args.args[1], {"models.fake.agent.model": "stub-small", "models.fake.agent.effort": "low"})
            models.cmd_models_use(self.ctx, argparse.Namespace(runtime="fake", model="default", effort=None, role="default", tier="custom", host=None))
            self.assertEqual(save.call_args.args[1], {"tiers.custom.fake.model": None})
            models.cmd_models_ctx(self.ctx, argparse.Namespace(runtime="fake", limit="60%", host="local"))
            self.assertEqual(save.call_args.args[1], {"context.fake.limit": None, "context.fake.limit_pct": 60})
            models.cmd_models_ctx(self.ctx, argparse.Namespace(runtime="fake", limit="auto", host=None))
            self.assertEqual(save.call_args.args[1], {"context.fake.limit": None, "context.fake.limit_pct": 70})

    def test_models_ctx_persists_shares_as_integers_and_validates_before_saving(self):
        self.patch("airship.runtimes.names", return_value=["fake"])
        saved = []
        def save(ctx, changes, host):
            saved.append(dict(changes))
        with mock.patch.object(models, "_save_changes", side_effect=save), mock.patch.object(models, "_window", return_value=200000):
            for share in ("70%", "0.7", "70"):
                with self.subTest(share=share):
                    result = models.cmd_models_ctx(self.ctx, argparse.Namespace(runtime="fake", limit=share, host=None))
                    expect = {"context.fake.limit": None, "context.fake.limit_pct": 70}
                    self.assertEqual(saved[-1], expect)
                    self.assertIs(type(saved[-1]["context.fake.limit_pct"]), int)
                    self.assertEqual(result["changed"], expect)
            # Out of range for the window: refused before anything is written.
            before = len(saved)
            self.assertError("invalid_ctx_limit", models.cmd_models_ctx, self.ctx, argparse.Namespace(runtime="fake", limit="350k", host=None))
            self.assertEqual(len(saved), before)
            result = models.cmd_models_ctx(self.ctx, argparse.Namespace(runtime="fake", limit="140000", host=None))
            self.assertEqual(result["changed"], {"context.fake.limit": 140000, "context.fake.limit_pct": None})
        # A stored limit the window no longer admits degrades `models defaults` to a per-runtime problem.
        self.ctx.cfg.raw.setdefault("context", {})["fake"] = {"limit": 350000, "limit_pct": None}
        with mock.patch.object(self.rt, "context_window", return_value=200000):
            result = models.cmd_models_defaults(self.ctx, argparse.Namespace())
        self.assertIn("fake", result["problems"])
        self.assertIn("airship models ctx fake auto", result["problems"]["fake"])
        self.assertEqual(result["runtimes"]["fake"], {})

    def test_notify_command_level_and_detached_stdin_runner(self):
        cfg = config.Config(raw={"notify": {"command": ["/fake/push", "--event"], "command_level": "urgent"}})
        ev = {"level": "normal", "body": "Body"}
        with mock.patch.object(util, "spawn_detached") as spawn:
            self.assertFalse(self.command_channel(cfg, ev))
            ev["level"] = "urgent"
            self.assertTrue(self.command_channel(cfg, ev))
        argv = spawn.call_args.args[0]
        self.assertEqual(argv[-2:], ["/fake/push", "--event"])
        self.assertEqual(json.loads(argv[-3]), ev)
        self.assertIn("input=event", argv[2])

    def test_auto_desktop_suppressed_when_app_seen(self):
        notify._app_seen()
        from airship.util import Proc
        # Call the real channel with a fake subprocess; no desktop tool runs.
        with mock.patch.object(util, "run", return_value=Proc(0, "Aqua\n", "")) as run:
            self.assertFalse(self.desktop_channel(self.cfg, {"title": "Title", "body": "Body"}))
            run.assert_not_called()

    def test_auto_desktop_hands_off_to_installed_app(self):
        from airship.util import Proc
        ev = {"title": "Title", "body": "Body"}
        with mock.patch.object(sys, "platform", "darwin"), \
             mock.patch.object(notify, "_installed_app", return_value=Path("/Applications/Airship.app")), \
             mock.patch.object(util, "run", return_value=Proc(0, "Aqua\n", "")) as run:
            self.assertTrue(self.desktop_channel(self.cfg, ev))
        argvs = [c.args[0] for c in run.call_args_list]
        self.assertIn(["open", "-g", "-j", "-b", notify.APP_BUNDLE_ID], argvs)
        self.assertFalse(any(a[0] == "osascript" for a in argvs))
        with mock.patch.object(sys, "platform", "darwin"), \
             mock.patch.object(notify, "_installed_app", return_value=None), \
             mock.patch.object(util, "run", return_value=Proc(0, "Aqua\n", "")) as run:
            self.assertTrue(self.desktop_channel(self.cfg, ev))
        self.assertEqual(run.call_args_list[-1].args[0][0], "osascript")

    def test_notifier_preserves_seq_from_other_event_writer(self):
        store.append_jsonl(paths.events_file(), {"seq": 30, "ts": util.now()})
        result = notify.emit("decision", "Title", "Body", fingerprint="next")
        self.assertEqual(result["seq"], 31)

    def test_framework_error_is_available_in_status_cache(self):
        self.fw.ticks.checks = [TickCheck("broken", "bad.py", applies_to="*")]
        with mock.patch("airship.framework.exec.call", side_effect=RuntimeError("failed")):
            tick.tick(self.ctx)
        cached = store.read_json(paths.state_dir() / "framework" / "status.json")
        self.assertEqual(cached["result"]["errors"][0]["id"], "broken")


class TestNativeContractEdges(InboxCase):
    def test_internal_clear_passes_adapter_gate_without_refresh_phase(self):
        state.update("planner", phase="clearing")
        old = self.rt.ready_for_input
        def gate(pv, st, obs):
            if st.get("phase"):
                return "refreshing"
            return old(pv, st, obs)
        with mock.patch.object(self.rt, "ready_for_input", side_effect=gate):
            self.assertEqual(delivery.ready(self.u, delivery._view(self.u)[1]), "refreshing")
            delivery._send_internal("planner", "/clear")
        self.assertEqual(self.server.sent[-1][1], "/clear")
        self.assertEqual(state.get("planner")["phase"], "clearing")

    def test_missing_runtime_beats_move_and_refresh_gate(self):
        state.update("planner", move={"id": "m"}, phase="clearing")
        with mock.patch.object(self.rt, "ready_for_input", return_value="not running"):
            self.assertEqual(delivery.ready(self.u, delivery._view(self.u)[1]), "not running")

    def test_clear_native_session_start_is_confirmation(self):
        state.update("planner", phase="clearing")
        old = self.rt.send
        def send(server, pane, text):
            old(server, pane, text)
            if text == "/clear":
                refresh.on_session_start("planner", {"source": "clear", "session_id": "new"})
                raise errors.not_ready("slash command did not submit a user turn", "not_submitted")
        with mock.patch.object(self.rt, "send", side_effect=send):
            self.assertEqual(refresh.clear_watch("planner")["result"], "refreshed")
        self.assertEqual(self.server.sent[-1][1], refresh.BUILTIN_RESUME)

    def test_host_document_drift_uses_self_identity(self):
        self.cfg.raw["hosts"]["remote"] = {"permissions": {"mode": "auto"}}
        doc = {"self": "remote", "host": {"permissions": {"mode": "auto"}}}
        self.assertEqual(permissions.drift(self.cfg, doc), [])

    def test_adopted_pane_does_not_write_to_a_reused_pid(self):
        self.u.in_place = True
        self.u.server = "foreign"
        self.u.pane_pid += 1
        foreign = mock.Mock()
        foreign.pane.return_value = self.server.rows[self.u.pane_id]
        with mock.patch("airship.host.tmux.ForeignServer", return_value=foreign), \
             mock.patch("airship.host.tmux.AdoptedPane") as handle:
            self.assertError("not_running", delivery._view, self.u)
        handle.return_value.send_text.assert_not_called()

    def test_stop_during_claim_does_not_begin_refresh(self):
        state.update("planner", ctx_tokens=190000)
        claimed = delivery.claim("planner")
        self.assertIsNone(refresh.on_stop("planner", {}))
        self.assertEqual(state.get("planner")["phase"], "")
        delivery.revert("planner", claimed)

    def test_framework_send_kind_defaults_and_status_collection_preserves_errors(self):
        self.fw.ticks.checks = [TickCheck("message", "message.py", applies_to="*")]
        self.fw.status.exec = "status.py"
        def call(fw, entry, hook, input, **kw):
            if hook == "status.collect":
                return {"host": {"chips": [{"text": "Ready", "tone": "ok"}]}, "units": {}}
            return {"actions": [{"unit": "planner", "text": "Continue"}]}
        with mock.patch("airship.framework.exec.call", side_effect=call):
            tick.tick(self.ctx)
        self.assertEqual(len(self.server.sent), 1)
        cache = store.read_json(paths.state_dir() / "framework" / "status.json")
        self.assertIn("errors", cache["result"])


class TestAuthorityAndRemotePlans(InboxCase):
    def test_pane_tags_preserve_lane_authority_when_state_missing(self):
        row = self.server.rows[self.u.pane_id]
        row.tags["role"] = "lane"
        state.delete("planner")
        foreign = mock.Mock()
        foreign.show_option.return_value = "planner"
        foreign.pane.return_value = row
        with mock.patch("airship.host.tmux.ForeignServer", return_value=foreign), \
             mock.patch.dict(os.environ, {"TMUX": "/tmp/fake,1,0", "TMUX_PANE": row.pane_id}):
            self.ctx.set("caller", policy.caller(self.cfg))
        self.assertError("lane_cannot_ask", policy.asker_for, self.ctx, "helper")

    def test_forwarded_external_metadata_survives(self):
        forwarded = {"kind": "external", "host": "controller", "client": "app", "tty": "/dev/tty-test"}
        with mock.patch.dict(os.environ, {"AIRSHIP_FORWARDED": "1", "AIRSHIP_CALLER": json.dumps(forwarded)}):
            c = policy.caller(self.cfg)
        self.assertEqual((c.host, c.client, c.source), ("controller", "app", "forwarded"))
        with mock.patch.dict(os.environ, {"AIRSHIP_FORWARDED": "1", "AIRSHIP_CALLER": "null"}):
            self.assertTrue(policy.caller(self.cfg).managed)

    def test_remote_plan_delegates_now_restarts_through_policy_push(self):
        from airship.model import Envelope
        from tests.fakes import FakeTransport
        self.cfg.raw["hosts"]["remote"] = {"ssh": "fake-peer"}
        remote_unit = {**self.u.to_json(), "host": "remote", "permissions": {"mode": "ask"}}
        def respond(host, argv):
            return Envelope(command=argv[0], host=host, data={"units": [remote_unit]} if argv[0] == "ls" else {})
        fake = FakeTransport({"remote": respond})
        with mock.patch("airship.transport.call", side_effect=fake.call), \
             mock.patch.object(config, "cmd_config_push", return_value={}) as push:
            result = permissions.change(self.ctx, "remote", "auto", "auto remote", "now")
        self.assertEqual(result["will_restart"], ["planner"])
        self.assertEqual(fake.calls[-1][2], ["ls", "--json"])
        self.assertFalse(any(call[2][0] == "restart" for call in fake.calls))
        self.assertEqual(push.call_args.args[1].permissions_apply, "now")
        self.assertFalse(state.get("planner").get("pending"))

    def test_no_app_read_is_not_fresh_at_epoch_zero(self):
        self.clock.advance(-util.now())
        self.assertFalse(notify._app_recent())
        notify._app_seen()
        self.assertTrue(notify._app_recent())


class TestWorkerPolicyAndRestartBudget(InboxCase):
    def test_pushed_stricter_policy_waits_for_next_restart(self):
        state.update("planner", permission="unattended", host_permission="unattended", permission_source="host")
        with mock.patch("airship.core.units.restart", return_value={}) as restart:
            result = tick.tick(self.ctx, fast=True)
        self.assertFalse(any(a["step"] == "apply" for a in result))
        restart.assert_not_called()
        self.assertEqual(state.get("planner")["pending"], {"permissions": "ask", "apply": "next-restart"})

    def test_pushed_looser_policy_waits_for_next_restart(self):
        self.ctx.set("host", HostConfig("local", permissions={"mode": "auto"}))
        state.update("planner", host_permission="ask", permission_source="host")
        with mock.patch("airship.core.units.restart") as restart:
            tick.tick(self.ctx, fast=True)
        restart.assert_not_called()
        self.assertEqual(state.get("planner")["pending"], {"permissions": "auto", "apply": "next-restart"})

    def test_explicit_stricter_unit_permission_does_not_loosen(self):
        self.ctx.set("host", HostConfig("local", permissions={"mode": "unattended"}))
        state.update("planner", host_permission="auto", permission_source="unit", permission="ask")
        tick.tick(self.ctx, fast=True)
        self.assertFalse(state.get("planner").get("pending"))

    def test_manual_restart_resets_tick_budget(self):
        self.cfg.raw["tick"] = {"max_restarts": 1, "restart_after_minutes": 0}
        state.update("planner", restart_times=[util.now() - 100], restart_giveup=False, started=util.now(), exited_seen=util.now())
        self.server.rows[self.u.pane_id].pane_dead = True
        with mock.patch("airship.core.units.restart", return_value={}) as restart:
            result = tick.tick(self.ctx)
        self.assertEqual(result[0]["result"], "restarted")
        restart.assert_called_once()


class TestFrameworkHookData(InboxCase):
    def test_tick_requests_include_activity_age_and_results(self):
        state.update("planner", idle_since=util.now() - 3600)
        store.write_json(paths.unit_dir("planner") / "result.json", {"summary": "done"})
        self.fw.ticks.checks = [TickCheck("idle-check", "idle.py", applies_to="*")]
        with mock.patch("airship.framework.exec.call", return_value={"actions": []}) as call:
            tick.tick(self.ctx)
        unit = call.call_args.args[3]["units"][0]
        self.assertEqual(unit["activity"], "idle")
        self.assertEqual(unit["since"], 6400)
        self.assertEqual(unit["result"], {"summary": "done"})

    def test_status_extras_reach_host_cache_and_unit_state(self):
        self.fw.status.exec = "status.py"
        result = {"units": {"planner": {"chips": [{"text": "Unit chip", "tone": "info"}], "data": {"count": 2}}},
                  "host": {"chips": [{"text": "Host chip", "tone": "ok"}], "data": {"total": 2}}}
        with mock.patch("airship.framework.exec.call", return_value=result):
            tick.tick(self.ctx)
        cached = store.read_json(paths.state_dir() / "framework" / "status.json")["result"]
        self.assertEqual(cached["chips"][0]["text"], "Host chip")
        self.assertEqual(state.get("planner")["framework_status"]["data"], {"count": 2})

    def test_repo_list_includes_untrusted_registered_repos(self):
        store.write_json(paths.repos_index(), {"repos": [{"identity": {"roots": ["tip"]}, "paths": ["/synthetic/repo"]}]})
        with mock.patch("airship.repo.checkout.trust_list", return_value=[]):
            result = policy.cmd_repo_ls(self.ctx, argparse.Namespace())
        self.assertFalse(result["repos"][0]["trusted"])


class TestNotificationChannelAgreement(InboxCase):
    def test_hook_and_screen_observers_share_dialog_fingerprint(self):
        self.server.screens[self.u.pane_id] = "Do you want to proceed?\n1. Yes\n2. No"
        blocked = self.rt.blocked(delivery._view(self.u)[1], {})
        with mock.patch.dict(os.environ, {"AIRSHIP_UNIT": "planner"}):
            hooks.handle("fake", "Notification", {"session_id": "sid", "notification_type": "permission_prompt", "message": "Permission needed"})
        notify.emit("blocked", "Title", blocked.text, unit="planner", fingerprint=blocked.fingerprint)
        self.assertEqual(sum(e["type"] == "blocked" for e in notify._recent()), 1)
        self.assertEqual(state.get("planner")["blocked"]["options"], ["Yes", "No"])
