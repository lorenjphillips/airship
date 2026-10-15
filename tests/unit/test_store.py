import json
import multiprocessing
import os
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock

from airship import store

WRITERS, WRITES = 8, 500


def _writer(path: str, wid: int, n: int) -> None:
    for i in range(n):
        store.update_json(path, lambda d: d.update({f"w{wid}": i, "total": d.get("total", 0) + 1}))


class TestStore(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def test_read_defaults(self):
        p = self.dir / "x.json"
        self.assertEqual(store.read_json(p, {"a": 1}), {"a": 1})
        p.write_text("")
        self.assertIsNone(store.read_json(p))
        p.write_text("{torn")
        self.assertEqual(store.read_json(p, []), [])
        default = {"k": []}
        store.read_json(self.dir / "none", default)["k"].append(1)
        self.assertEqual(default, {"k": []})

    def test_write_is_atomic_and_private(self):
        p = self.dir / "sub" / "x.json"
        store.write_json(p, {"a": 1})
        self.assertEqual(json.loads(p.read_text()), {"a": 1})
        self.assertEqual(p.stat().st_mode & 0o777, 0o600)
        with mock.patch("airship.store.os.replace", side_effect=OSError("killed")):
            with self.assertRaises(OSError):
                store.write_json(p, {"a": 2})
        self.assertEqual(json.loads(p.read_text()), {"a": 1})
        self.assertEqual([f.name for f in p.parent.iterdir()], ["x.json"])  # no tmp left

    def test_update_json_return_and_mutate(self):
        p = self.dir / "s.json"
        self.assertEqual(store.update_json(p, lambda d: {"n": 1}), {"n": 1})
        self.assertEqual(store.update_json(p, lambda d: d.update(n=2)), {"n": 2})

    def test_locked_is_reentrant(self):
        lock = self.dir / "a.lock"
        with store.locked(lock):
            with store.locked(lock):
                store.update_json(self.dir / "a", lambda d: d.update(x=1))
        self.assertTrue(lock.exists())

    def test_concurrent_processes_never_tear_or_lose(self):
        p = str(self.dir / "c.json")
        ctx = multiprocessing.get_context("fork" if hasattr(os, "fork") else "spawn")
        procs = [ctx.Process(target=_writer, args=(p, w, WRITES)) for w in range(WRITERS)]
        stop = threading.Event()
        torn = []

        def reader():
            while not stop.is_set():
                try:
                    text = Path(p).read_text()
                except FileNotFoundError:
                    continue
                if text:
                    try:
                        json.loads(text)
                    except ValueError:
                        torn.append(text)

        for pr in procs:  # fork before the reader thread exists
            pr.start()
        t = threading.Thread(target=reader)
        t.start()
        for pr in procs:
            pr.join(120)
        stop.set()
        t.join()
        data = store.read_json(p)
        self.assertEqual(torn, [])
        self.assertEqual(data["total"], WRITERS * WRITES)
        for w in range(WRITERS):
            self.assertEqual(data[f"w{w}"], WRITES - 1)

    def test_jsonl(self):
        p = self.dir / "e.jsonl"
        for i in range(3):
            store.append_jsonl(p, {"i": i})
        with open(p, "a") as fh:
            fh.write("{torn\n")
        self.assertEqual(store.read_jsonl(p), [{"i": 0}, {"i": 1}, {"i": 2}])
        self.assertEqual(store.read_jsonl(p, limit=2), [{"i": 2}])
        self.assertEqual(store.read_jsonl(self.dir / "none"), [])
