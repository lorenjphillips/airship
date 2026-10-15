"""Real bundle/control/decision carry with fake panes and runtime, on separate homes."""
import contextlib
import io
import os
from pathlib import Path
import tempfile
import unittest
from unittest import mock

from airship import paths, store, util
from airship.config import Config
from airship.context import Ctx
from airship.core import state
from airship.model import Caps, Unit
from airship.moves import hostops, records, stream
from tests.fakes import FakeRuntime, FakeServer

MID = "mv-20300101T000000-worker-a1b2"
DID = "d-123456abcdef"


class TestProtocolIntegration(unittest.TestCase):
    def test_directory_unit_and_parked_answer_travel(self):
        with tempfile.TemporaryDirectory() as root, contextlib.ExitStack() as stack:
            root = Path(root)
            source_home, dest_home, cwd = root / "source-home", root / "dest-home", root / "workspace"
            cwd.mkdir()
            (cwd / "work.txt").write_bytes(b"staged work\0with bytes\xff")
            (cwd / "script").write_text("run")
            (cwd / "script").chmod(0o755)
            rt = FakeRuntime()
            stack.enter_context(mock.patch("airship.runtimes.get", return_value=rt))
            source_server, dest_server = FakeServer("source-test"), FakeServer("dest-test")
            row = source_server.new_session("worker", ["fake-agent"], cwd=str(cwd))
            source_server.screens[row.pane_id] = "> "
            source_unit = Unit("worker", "box-a", caps=Caps(inbox=True), runtime="fake", dir=str(cwd),
                               pane_id=row.pane_id, pane_pid=row.pane_pid, target=row.target, session_id="same-session")
            spec = {"name": "worker", "role": "agent", "kind": "session", "runtime": "fake", "cwd": str(cwd),
                    "session_id": "same-session", "caps": {"inbox": True}}
            cfg = Config(raw={"self": "box-a", "hosts": {"box-a": {}, "box-b": {}}, "moves": {}})
            src_ctx, dst_ctx = Ctx(cfg=cfg, host_id="box-a"), Ctx(cfg=cfg, host_id="box-b")
            stack.enter_context(mock.patch.object(hostops, "_runtime", return_value=rt))
            stack.enter_context(mock.patch.object(hostops.procs, "proc_table", return_value=[]))
            stack.enter_context(mock.patch.object(hostops, "_fast_dest"))
            stack.enter_context(mock.patch.object(hostops.facts, "source_facts", return_value={}))
            stack.enter_context(mock.patch.object(hostops.checks, "run_source", return_value=[]))
            stack.enter_context(mock.patch.object(hostops.freeze, "classify", return_value={"agent": [100], "children": [], "strays": []}))
            stack.enter_context(mock.patch.object(hostops.placement, "reserve", return_value={"id": "reservation"}))
            stack.enter_context(mock.patch.object(hostops.placement, "release_reservation"))
            with mock.patch.dict(os.environ, AIRSHIP_HOME=str(source_home)), \
                    mock.patch.object(hostops.units, "find", return_value=source_unit), \
                    mock.patch.object(hostops.tmux, "managed", return_value=source_server):
                state.update("worker", role="agent", runtime="fake", caps={"inbox": True}, dir=str(cwd),
                             session_id="same-session", pane_id=row.pane_id, pane_pid=row.pane_pid, outbox=[{"text": "queued"}])
                store.write_json(paths.unit_dir("worker") / "spec.json", spec)
                store.write_json(paths.unit_dir("worker") / "runner.json", {"finished": ["step-one"]})
                store.write_json(paths.unit_dir("worker") / "settings.json", {"host_generated": True})
                store.write_json(paths.decision_file(DID), {"id": DID, "host": "box-a", "asker": {"kind": "unit", "unit": "worker"},
                    "status": "answered", "question": "Which approach?", "answer": "exact\nanswer", "delivered": False})
                rec = hostops._lease_source(src_ctx, MID, {"unit": "worker", "to": "box-b", "spec": spec, "opts": {}})
                def kill(pids, grace=5):
                    row.pane_dead = True
                    return []
                with mock.patch.object(hostops.freeze, "kill_and_confirm", side_effect=kill):
                    rec = hostops._export(src_ctx, MID)
                self.assertEqual(rec["state"], "snapshotted")
                self.assertEqual((cwd / "work.txt").read_bytes(), b"staged work\0with bytes\xff")
                self.assertFalse((paths.move_file(MID, "") / "unit" / "settings.json").exists())
                self.assertEqual(store.read_json(paths.decision_file(DID))["status"], "moving")
                wire = io.BytesIO()
                stream.send(src_ctx, MID, wire)
                manifest_schema = Path(hostops.__file__).resolve().parents[1] / "data" / "schemas" / "manifest.json"
                self.assertEqual(util.schema_errors(store.read_json(manifest_schema), rec["manifest"]), [])
                sha = rec["manifest_sha256"]
                fence = hostops.run_op(src_ctx, "fence", MID, {})
            with mock.patch.dict(os.environ, AIRSHIP_HOME=str(dest_home)), \
                    mock.patch.object(hostops.tmux, "managed", return_value=dest_server):
                hostops._reserve(dst_ctx, MID, {"source": "box-a", "spec": spec, "opts": {}})
                rec = records.load(MID, "dst")
                rec["manifest_sha256"] = sha
                records.save(MID, "dst", rec)
                stream.recv(dst_ctx, MID, io.BytesIO(wire.getvalue()))
                rec = hostops._prepare(dst_ctx, MID)
                self.assertEqual(rec["state"], "prepared")
                landed = Path(rec["cwd"])
                self.assertEqual((landed / "work.txt").read_bytes(), b"staged work\0with bytes\xff")
                self.assertEqual((landed / "script").stat().st_mode & 0o777, 0o755)
                self.assertEqual(store.read_json(paths.unit_dir("worker") / "runner.json"), {"finished": ["step-one"]})
                self.assertEqual(store.read_json(paths.decision_file(DID))["status"], "moving")
                def start(ctx, request, **kw):
                    self.assertEqual(kw["resume"], "same-session")
                    self.assertIsNone(kw["prompt"])
                    dest_row = dest_server.new_session("worker", ["fake-agent"], cwd=request.cwd)
                    dest_server.screens[dest_row.pane_id] = "> "
                    state.update("worker", role="agent", runtime="fake", settings={"move_id": MID},
                                 pane_id=dest_row.pane_id, pane_pid=dest_row.pane_pid)
                    return Unit("worker", "box-b", runtime="fake", pane_id=dest_row.pane_id,
                                pane_pid=dest_row.pane_pid, target=dest_row.target, dir=request.cwd, session_id="same-session")
                with mock.patch.object(hostops.units, "start", side_effect=start):
                    # find the fake destination only after its launch is recorded.
                    with mock.patch.object(hostops.units, "find", side_effect=lambda name: Unit("worker", "box-b", runtime="fake",
                        pane_id=next(iter(dest_server.rows)), pane_pid=next(iter(dest_server.rows.values())).pane_pid,
                        target=next(iter(dest_server.rows.values())).target, dir=rec["cwd"], session_id="same-session")):
                        rec["fence"] = fence
                        records.save(MID, "dst", rec)
                        rec = hostops._commit(dst_ctx, MID)
                        self.assertEqual(rec["state"], "live")
                        self.assertEqual(len(dest_server.sent), 1)
                        self.assertEqual(state.get("worker")["outbox"], [{"text": "queued"}])
                        restored = store.read_json(paths.decision_file(DID))
                        self.assertEqual(restored["status"], "answered")
                        self.assertEqual(restored["answer"], "exact\nanswer")
                dest_proof = rec
            with mock.patch.dict(os.environ, AIRSHIP_HOME=str(source_home)), \
                    mock.patch.object(hostops.units, "find", return_value=source_unit), \
                    mock.patch.object(hostops.tmux, "managed", return_value=source_server):
                src = hostops.run_op(src_ctx, "release", MID, {"dest": dest_proof})
                self.assertEqual(src["state"], "released")
                self.assertTrue((paths.moves_dir() / "retained" / MID / "manifest.json").exists())
                self.assertFalse(paths.decision_file(DID).exists())
                self.assertTrue((cwd / "work.txt").exists())
