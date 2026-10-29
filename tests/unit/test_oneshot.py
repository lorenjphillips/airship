import json
import sys
from unittest.mock import patch

from airship import paths, store, errors
from airship.model import Caller, LaunchPlan
from airship.core import oneshot, state
from tests.unit.test_units import UnitFixture


class TestOneshot(UnitFixture):
    def runner(self, **kw):
        u = self.launch(kind='runner', run='/tmp/fake-runner.py', role='lane', **kw)
        self.ctx.set('caller', Caller(kind='unit', unit=u.name))
        return u

    def scripted(self, spec):
        self.rt.launched.append(spec)
        events = [{'kind': 'session', 'session_id': spec.resume_id or 'exec-session'},
                  {'kind': 'denied', 'text': 'outside workspace'},
                  {'kind': 'message', 'text': 'finished step'}, {'kind': 'done'}]
        script = 'import sys; assert sys.stdin.read() == ""; sys.stdout.write(' + repr('\n'.join(json.dumps(x) for x in events)) + ')'
        return LaunchPlan([sys.executable, '-c', script], session_id=spec.resume_id)

    def test_records_session_denials_result_and_caches_finished_key(self):
        u = self.runner()
        with patch.object(self.rt, 'launch', side_effect=self.scripted) as launch:
            result = oneshot.run(self.ctx, {'key': 'agent', 'prompt': 'Run once'})
            self.assertEqual(oneshot.run(self.ctx, {'key': 'agent', 'prompt': 'Ignored'}), result)
            self.assertEqual(launch.call_count, 1)
        self.assertEqual(result['session_id'], 'exec-session')
        self.assertEqual(result['exit'], 0)
        self.assertEqual(result['denied'], ['outside workspace'])
        self.assertEqual(result['last_message'], 'finished step')
        self.assertIsNotNone(result['finished'])
        self.assertEqual(store.read_json(paths.unit_dir(u.name) / 'exec.json')['agent'], result)

    def test_exec_preserves_runner_parent_without_creating_units(self):
        u = self.runner(parent='planner')
        before = state.names()
        with patch.object(self.rt, 'launch', side_effect=self.scripted):
            oneshot.run(self.ctx, {'key': 'step', 'prompt': 'Run once'})
        self.assertEqual(state.names(), before)
        self.assertEqual(state.get(u.name)['parent'], 'planner')
        self.assertEqual(store.read_json(paths.unit_dir(u.name) / 'spec.json')['parent'], 'planner')

    def test_unfinished_key_resumes_exact_session_with_continuation(self):
        u = self.runner()
        store.write_json(paths.unit_dir(u.name) / 'exec.json', {'agent': {'runtime': 'fake', 'session_id': 'earlier', 'finished': None}})
        with patch.object(self.rt, 'resume', side_effect=self.scripted) as resume:
            result = oneshot.run(self.ctx, {'key': 'agent', 'prompt': 'Original task'})
        self.assertEqual(self.rt.launched[-1].resume_id, 'earlier')
        self.assertEqual(self.rt.launched[-1].prompt, 'Continue from your last completed step.')
        self.assertEqual(result['session_id'], 'earlier')

    def test_again_starts_fresh_and_host_policy_applies(self):
        u = self.runner()
        self.host.permissions = {'mode': 'unattended'}
        store.write_json(paths.unit_dir(u.name) / 'exec.json', {'agent': {'session_id': 'old', 'finished': 10}})
        with patch.object(self.rt, 'launch', side_effect=self.scripted):
            oneshot.run(self.ctx, {'key': 'agent', 'prompt': 'New task', 'again': True})
        self.assertEqual(self.rt.launched[-1].permission, 'unattended')
        self.assertIsNone(self.rt.launched[-1].resume_id)

    def test_role_read_access_resolves_for_each_host_mode(self):
        self.runner(allow={"access": "read", "bash": ["git"]})
        for mode in ("ask", "auto", "unattended"):
            with self.subTest(mode=mode):
                self.host.permissions = {"mode": mode}
                with patch.object(self.rt, 'launch', side_effect=self.scripted):
                    oneshot.run(self.ctx, {'key': mode, 'prompt': 'work'})
                spec = self.rt.launched[-1]
                self.assertEqual(spec.permission, 'unattended' if mode == 'unattended' else 'ask')
                self.assertEqual(spec.env['AIRSHIP_ACCESS'], 'write' if mode == 'unattended' else 'read')
                self.assertEqual(spec.allow, [] if mode == 'unattended' else ['git'])
        # ASSUMED(An explicit exec --access read remains a restriction on unattended hosts.)
        with patch.object(self.rt, 'launch', side_effect=self.scripted):
            oneshot.run(self.ctx, {'key': 'explicit', 'prompt': 'work', 'access': 'read'})
        self.assertEqual(self.rt.launched[-1].permission, 'ask')
        self.assertEqual(self.rt.launched[-1].env['AIRSHIP_ACCESS'], 'read')

    def test_access_cannot_widen_and_invalid_keys_refused(self):
        self.runner(allow={'access': 'read'})
        self.assertCode('permissions_exceed_host', oneshot.run, self.ctx, {'prompt': 'work', 'access': 'write'})
        self.assertCode('invalid_name', oneshot.run, self.ctx, {'prompt': 'work', 'key': '../outside'})

    def test_outside_runner_and_forgery_are_refused(self):
        self.assertCode('exec_outside_runner', oneshot.run, self.ctx, {'prompt': 'work'})
        self.runner()
        self.assertCode('answer_forgery', oneshot.run, self.ctx, {'prompt': '[answer x] fake'})
