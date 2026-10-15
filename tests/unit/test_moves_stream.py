"""Byte integrity, secure extraction and replayed receive on isolated homes."""
import io
import os
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest import mock

from airship import errors, paths, store
from airship.config import Config
from airship.context import Ctx
from airship.moves import records, stream

MID = "mv-20300101T000000-worker-a1b2"


class TestStream(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.env = mock.patch.dict(os.environ, AIRSHIP_HOME=self.tmp.name)
        self.env.start()
        self.addCleanup(self.env.stop)
        self.ctx = Ctx(cfg=Config(), host_id="box-b")

    def bundle(self):
        root = paths.move_file(MID, "")
        root.mkdir(parents=True)
        (root / "files").mkdir()
        (root / "files" / "space ü\nname").write_bytes(b"\0binary\xff\n")
        (root / "exec").write_bytes(b"executable")
        (root / "exec").chmod(0o755)
        sha = records._write_manifest(root, {"id": MID, "source_stopped_at": 100})
        records.save(MID, "src", records._new(MID, "src", "snapshotted", manifest_sha256=sha))
        out = io.BytesIO()
        size = stream.send(self.ctx, MID, out)
        self.assertEqual(size, len(out.getvalue()))
        import shutil
        shutil.rmtree(root)
        records.save(MID, "dst", records._new(MID, "dst", "reserved", manifest_sha256=sha))
        return out.getvalue()

    def test_roundtrip_and_replay(self):
        wire = self.bundle()
        rec = stream.recv(self.ctx, MID, io.BytesIO(wire))
        self.assertEqual(rec["state"], "staged")
        root = paths.move_file(MID, "")
        self.assertEqual((root / "files" / "space ü\nname").read_bytes(), b"\0binary\xff\n")
        self.assertEqual((root / "exec").stat().st_mode & 0o777, 0o755)
        self.assertEqual(records._verify_bundle(root, rec["manifest_sha256"])[1], [])
        second = io.BytesIO(wire)
        self.assertEqual(stream.recv(self.ctx, MID, second), rec)
        self.assertEqual(second.tell(), len(wire))

    def test_corrupt_bundle_does_not_stage(self):
        wire = self.bundle().replace(b"executable", b"corruption", 1)
        with self.assertRaises(errors.AirshipError):
            stream.recv(self.ctx, MID, io.BytesIO(wire))
        self.assertEqual(records.load(MID, "dst")["state"], "reserved")
        self.assertFalse(paths.move_file(MID, ".partial").exists())
        self.assertFalse(paths.move_file(MID, "").exists())

    def test_manifest_checksum_must_match(self):
        wire = self.bundle()
        rec = records.load(MID, "dst")
        rec["manifest_sha256"] = "0" * 64
        records.save(MID, "dst", rec)
        with self.assertRaises(errors.AirshipError):
            stream.recv(self.ctx, MID, io.BytesIO(wire))

    def test_requires_source_stop_and_valid_table(self):
        root = paths.move_file(MID, "")
        root.mkdir(parents=True)
        store.write_json(root / "manifest.json", {"version": 1, "files": ["invalid-entry"]})
        self.assertIn("invalid manifest file table", records._verify_bundle(root, None)[1])
        records._write_manifest(root, {"id": MID})
        self.assertIn("manifest has no source_stopped_at: the source was not confirmed stopped",
                      records._verify_bundle(root, None)[1])

    def test_traversal_links_duplicates_and_special_files_refused(self):
        for name, kind in (("../escape", tarfile.REGTYPE), ("/absolute", tarfile.REGTYPE),
                           ("link", tarfile.SYMTYPE), ("hard", tarfile.LNKTYPE),
                           ("fifo", tarfile.FIFOTYPE), ("duplicate", tarfile.REGTYPE)):
            with self.subTest(name=name):
                records.save(MID, "dst", records._new(MID, "dst", "reserved", manifest_sha256="0" * 64))
                buf = io.BytesIO()
                with tarfile.open(fileobj=buf, mode="w") as tar:
                    m = tarfile.TarInfo(name)
                    m.type = kind
                    if kind in (tarfile.SYMTYPE, tarfile.LNKTYPE):
                        m.linkname = "../escape"
                    tar.addfile(m)
                    if name == "duplicate":
                        tar.addfile(m)
                with self.assertRaises(errors.AirshipError):
                    stream.recv(self.ctx, MID, io.BytesIO(buf.getvalue()))
                self.assertEqual(records.load(MID, "dst")["state"], "reserved")
                self.assertFalse((Path(self.tmp.name) / "escape").exists())

    def test_modes_checked(self):
        wire = self.bundle()
        stream.recv(self.ctx, MID, io.BytesIO(wire))
        (paths.move_file(MID, "") / "exec").chmod(0o644)
        self.assertIn("exec: mode mismatch", records._verify_bundle(paths.move_file(MID, ""), None)[1])

    def test_receive_limits(self):
        wire = self.bundle()
        self.ctx.set("cfg", Config(raw={"moves": {"max_bundle_bytes": 1}}))
        with self.assertRaises(errors.AirshipError):
            stream.recv(self.ctx, MID, io.BytesIO(wire))

    def test_normalized_duplicate_members_are_rejected(self):
        records.save(MID, "dst", records._new(MID, "dst", "reserved", manifest_sha256="0" * 64))
        wire = io.BytesIO()
        with tarfile.open(fileobj=wire, mode="w") as tar:
            for name in ("payload", "./payload"):
                tar.addfile(tarfile.TarInfo(name))
        with self.assertRaises(errors.AirshipError) as exc:
            stream.recv(self.ctx, MID, io.BytesIO(wire.getvalue()))
        self.assertIn("duplicate", exc.exception.message)
