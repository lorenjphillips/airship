import concurrent.futures
import copy
from unittest.mock import Mock, patch

from airship import errors, paths, store
from airship.core import placement, state, adopt, units
from airship.model import Capacity, Unit, HostConfig
from tests.unit.test_units import UnitFixture


class TestPlacement(UnitFixture):
    def cap(self, **kw):
        return Capacity(mem_free_pct=80, disk_free_gb=100, **kw)

    def test_fit_all_constraints(self):
        self.assertEqual(placement.fits(self.cap(), 'agent', None), '')
        for cap, weight, reason in ((self.cap(slots=1, used=1), None, 'no free slots'),
                                    (self.cap(slots=1, reserved=1), None, 'no free slots'),
                                    (self.cap(heavy_slots=0), 'heavy', 'no heavy slots'),
                                    (self.cap(accepts=['lane']), None, 'role agent not accepted')):
            self.assertEqual(placement.fits(cap, 'agent', weight), reason)
        cap = self.cap()
        cap.mem_free_pct = 0
        self.assertIn('memory', placement.fits(cap, 'agent', None))
        cap.mem_free_pct = 80
        cap.disk_free_gb = 0
        self.assertIn('disk', placement.fits(cap, 'agent', None))

    def test_capacity_error_names_limit_and_remedy(self):
        e = placement._capacity_error(self.ctx, 'box-a', 'agent', self.cap(slots=4, used=4), 'no free slots')
        self.assertEqual((e.kind, e.message), ('no_capacity', 'box-a: all 4 slots are in use'))
        self.assertIn('airship host set box-a --slots 8', e.hint)
        self.assertEqual(e.details['host'], 'box-a')

    def test_capacity_counts_all_roles_dead_and_reservations(self):
        first = self.launch('first', role='orchestrator', weight='heavy')
        second = self.launch('second', role='lane')
        self.server.rows[second.pane_id].pane_dead = True
        rec = placement.reserve(self.ctx, 'local', role='agent', weight='heavy', name='reserved')
        cap = placement.capacity(self.ctx, 'local')
        self.assertEqual((cap.used, cap.reserved, cap.heavy_used), (1, 1, 2))
        placement.release_reservation(self.ctx, 'local', rec['id'])
        self.assertEqual(placement.capacity(self.ctx, 'local').reserved, 0)

    def test_reservation_expiry_idempotence_and_launch_consumes_it(self):
        rec = placement.reserve(self.ctx, 'local', role='agent', weight=None, name='worker', move_id='move-token')
        again = placement.reserve(self.ctx, 'local', role='agent', weight=None, name='worker', move_id='move-token')
        self.assertEqual(rec, again)
        self.host.slots = 1
        u = self.launch(settings={"move_id": "move-token"})
        self.assertEqual(placement.capacity(self.ctx, 'local').reserved, 0)
        store.write_json(paths.state_dir() / 'reservations.json', [{'id': 'expired', 'expires': 1}])
        self.assertEqual(placement.capacity(self.ctx, 'local').reserved, 0)

    def test_competing_reservations_never_overbook(self):
        self.host.slots = 1
        def reserve(i):
            try:
                return placement.reserve(self.ctx, 'local', role='agent', weight=None, name='worker-' + str(i))
            except errors.AirshipError as e:
                return e.code
        with concurrent.futures.ThreadPoolExecutor(max_workers=6) as pool:
            results = list(pool.map(reserve, range(6)))
        self.assertEqual(sum(isinstance(r, dict) for r in results), 1)
        self.assertEqual(results.count('no_capacity'), 5)

    def test_place_tags_preference_score_and_failure_details(self):
        hosts = [HostConfig('box-a'), HostConfig('box-b')]
        caps = {'box-a': self.cap(slots=3, tags=['docker']), 'box-b': self.cap(slots=4)}
        with patch('airship.inventory.hosts', return_value=hosts), patch.object(placement, 'capacity', side_effect=lambda ctx, h: caps[h]):
            self.assertEqual(placement.place(self.ctx, 'agent', None), 'box-b')
            self.assertEqual(placement.place(self.ctx, 'agent', None, prefer=['box-a']), 'box-a')
            self.assertEqual(placement.place(self.ctx, 'agent', None, need_tags=['docker']), 'box-a')
            err = self.assertCode('no_capacity', placement.place, self.ctx, 'agent', None, need_tags=['gpu'])
            self.assertEqual(set(err.details['hosts']), {'box-a', 'box-b'})

    def test_adopted_workloads_count_but_watched_and_released_panes_do_not(self):
        row = self.foreign_pane()
        self.assertEqual(placement.capacity(self.ctx, 'local').used, 0)
        u = adopt.adopt(self.ctx, 'default:' + row.pane_id, name='watched-worker')
        cap = placement.capacity(self.ctx, 'local')
        self.assertEqual(cap.used, 1)
        self.assertEqual(cap.occupants['units_by_role']['agent'][0]['name'], u.name)
        self.assertTrue(cap.occupants['units_by_role']['agent'][0]['in_place'])
        adopt.release(self.ctx, u.name)
        self.assertEqual(placement.capacity(self.ctx, 'local').used, 0)

    def test_capacity_errors_explain_units_reservations_and_heavy_use(self):
        self.launch('coordinator', role='orchestrator', weight='heavy')
        rec = placement.reserve(self.ctx, 'local', role='lane', weight='heavy', name='pending')
        self.host.slots = 2
        err = self.assertCode('no_capacity', self.launch, 'blocked-worker')
        self.assertIn('local', err.message)
        cap = err.details['capacity']['local']
        self.assertEqual((cap['used'], cap['reserved'], cap['heavy_used']), (1, 1, 2))
        self.assertEqual(cap['occupants']['units_by_role']['orchestrator'][0]['name'], 'coordinator')
        self.assertEqual(cap['occupants']['reservations'][0]['id'], rec['id'])
        err = self.assertCode('no_capacity', placement.reserve, self.ctx, 'local',
                              role='agent', weight=None, name='another')
        self.assertEqual(err.details['host'], 'local')

    def test_role_rejection_names_host_and_suggests_placement(self):
        self.host.accepts = ['agent']
        err = self.assertCode('no_capacity', self.launch, 'worker', role='lane')
        self.assertEqual(err.message, 'local: role lane not accepted')
        self.assertEqual(err.details['hosts'], {'local': 'role lane not accepted'})
        self.assertIn('--host auto', err.hint)
        self.assertNotIn('hosts accepting', err.hint)
        others = [Mock(id='build-box', accepts=['lane']), Mock(id='local', accepts=['agent'])]
        with patch.object(placement.inventory, 'hosts', return_value=others):
            self.assertIn('hosts accepting lane: build-box', placement._remedy(self.ctx, 'lane', 'role lane not accepted'))

    def test_explicit_placement_error_only_checks_requested_host(self):
        with patch('airship.inventory.get', return_value=HostConfig('build-box')), \
             patch.object(placement, 'capacity', return_value=self.cap(slots=0)) as capacity:
            err = self.assertCode('no_capacity', placement.place, self.ctx, 'lane', None, want='build-box')
        capacity.assert_called_once_with(self.ctx, 'build-box')
        self.assertEqual(err.details['hosts'], {'build-box': 'no free slots'})
        self.assertEqual(set(err.details['capacity']), {'build-box'})
        self.assertIn('build-box', err.message)

    def test_heavy_capacity_error_names_heavy_occupants(self):
        self.host.heavy_slots = 1
        self.launch('heavy-worker', role='lane', weight='heavy')
        err = self.assertCode('no_capacity', self.launch, 'next-heavy', weight='heavy')
        self.assertIn('no heavy slots', err.message)
        cap = err.details['capacity']['local']
        self.assertEqual((cap['heavy_slots'], cap['heavy_used']), (1, 1))
        self.assertEqual(cap['occupants']['units_by_role']['lane'][0]['weight'], 'heavy')

    def test_forwarded_dry_run_never_reconsiders_other_hosts(self):
        from airship.model import UnitSpec
        self.ctx.forwarded = True
        self.ctx.dry_run = True
        self.host.slots = 0
        with patch.object(placement, 'place') as place:
            u = units.start(self.ctx, UnitSpec('preview', role='lane', host='auto', cwd=self.cwd))
            rows = units.preflight(self.ctx, u)
        place.assert_not_called()
        slot = next(r for r in rows if r['id'] == 'slot')
        self.assertIn('local', slot['title'])
        self.assertEqual(slot['detail']['host'], 'local')
        self.assertEqual(slot['detail']['capacity']['slots'], 0)

    def test_evacuation_is_pure_heavy_first_and_reserves_as_it_plans(self):
        caps = {'box-a': self.cap(slots=1, heavy_slots=1), 'box-b': self.cap(slots=1, heavy_slots=0)}
        original = copy.deepcopy(caps)
        us = [Unit('light', 'local'), Unit('heavy', 'local', weight='heavy')]
        with patch('airship.inventory.hosts', return_value=[HostConfig('box-a'), HostConfig('box-b')]):
            plan = placement.plan_evacuation(us, caps, 'local', self.cfg)
        self.assertEqual([(p['unit'], p['to']) for p in plan], [('local:heavy', 'box-a'), ('local:light', 'box-b')])
        self.assertEqual(caps, original)

    def test_capacity_has_no_screen_captures(self):
        self.launch()
        self.server.calls.clear()
        placement.capacity(self.ctx, 'local')
        self.assertFalse(any(verb == 'capture-pane' for verb, _ in self.server.calls))
