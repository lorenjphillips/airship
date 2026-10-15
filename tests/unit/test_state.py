import concurrent.futures

from airship import paths, store
from airship.core import state
from tests.unit.test_units import UnitFixture


class TestState(UnitFixture):
    def test_locked_concurrent_updates_preserve_fields(self):
        def change(i):
            state.mutate("counter", lambda st: st.update(count=st.get("count", 0) + 1))
            state.update("counter", **{f"field_{i}": i})
        with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
            list(pool.map(change, range(80)))
        st = state.get("counter")
        self.assertEqual(st["count"], 80)
        self.assertEqual(len([k for k in st if k.startswith("field_")]), 80)

    def test_rename_delete_and_names(self):
        state.update("worker", role="agent")
        store.write_json(paths.state_dir() / "activity.json", {"cache": {}})
        store.write_json(paths.state_dir() / "corrupt.json", {"other": True})
        self.assertEqual(state.names(), ["worker"])
        state.rename("worker", "renamed")
        self.assertIsNone(state.get("worker"))
        self.assertEqual(state.get("renamed")["name"], "renamed")
        state.delete("renamed")
        self.assertIsNone(state.get("renamed"))
        self.assertTrue(store.lock_path(paths.unit_state("renamed")).exists())
        state.delete("renamed")

    def test_lease_idempotent_and_competing_lease_refused(self):
        self.launch()
        first = state.lease("worker", "move-a", "source", "export")
        second = state.lease("worker", "move-a", "source", "fenced")
        self.assertEqual(first["since"], second["since"])
        self.assertEqual(state.leased("worker")["phase"], "fenced")
        self.assertCode("unit_moving", state.lease, "worker", "move-b", "source", "export")
        state.release_lease("worker")
        self.assertIsNone(state.leased("worker"))
        state.release_lease("worker")
        self.assertCode("unit_not_found", state.lease, "missing", "move-a", "source", "export")

    def test_missing_source_or_taken_rename(self):
        state.update("first", role="agent")
        state.update("second", role="agent")
        self.assertCode("already_exists", state.rename, "first", "second")
        self.assertCode("unit_not_found", state.rename, "missing", "new")
