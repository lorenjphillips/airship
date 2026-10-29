"""core/uploads.py: `upload` on the controller and `_upload` on the receiving host.

The remote host is a second throwaway AIRSHIP_HOME; `transport.call` is replaced by an in-process
call of `_upload` there, so the tar stream crosses the same boundary it would over ssh.
"""

import io
import os
import stat
import tarfile
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

from airship import config, transport
from airship.cli import main
from airship.core import uploads
from airship.model import Envelope
from tests.fakes import FakeTransport


def _tar(*members: tuple[tarfile.TarInfo, bytes | None]) -> bytes:
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w", format=tarfile.PAX_FORMAT) as tar:
        for ti, body in members:
            tar.addfile(ti, io.BytesIO(body) if body is not None else None)
    return buf.getvalue()


def _info(name: str, kind: bytes = tarfile.REGTYPE, body: bytes = b"x", **kw) -> tuple:
    ti = tarfile.TarInfo(name)
    ti.type = kind
    ti.size = len(body) if kind == tarfile.REGTYPE else 0
    for k, v in kw.items():
        setattr(ti, k, v)
    return ti, body if kind == tarfile.REGTYPE else None


class UploadTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="airship-upload-")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.controller = self.root / "controller"
        self.remote = self.root / "remote"
        self.src = self.root / "src"
        for d in (self.controller, self.remote, self.src):
            d.mkdir()
        env = mock.patch.dict(os.environ, {"AIRSHIP_HOME": str(self.controller)})
        env.start()
        self.addCleanup(env.stop)
        for key in ("AIRSHIP_FORWARDED", "AIRSHIP_JSON"):
            os.environ.pop(key, None)
        cwd = os.getcwd()
        os.chdir(self.src)
        self.addCleanup(os.chdir, cwd)
        self.cfg = config.Config(raw={"self": "desk", "hosts": {"desk": {}, "box-a": {"ssh": "box-a"}}})
        self.calls = []

    def upload(self, *argv: str) -> Envelope:
        return main.dispatch(["upload", *argv], {"cfg": self.cfg, "host_id": "desk"})

    def receive(self, payload: bytes) -> Envelope:
        """`_upload` on the remote host's home, as ssh would run it."""
        with mock.patch.dict(os.environ, {"AIRSHIP_HOME": str(self.remote)}):
            return main.dispatch(["_upload"], {"stdin": io.BytesIO(payload)})

    def fake_call(self, cfg, host, argv, *, timeout=60, input=None):
        self.calls.append((host, list(argv)))
        self.assertEqual((host, argv), ("box-a", ["_upload"]))
        return self.receive(input)

    def no_call(self, *a, **kw):
        raise AssertionError("transport.call must not run")

    def upload_dirs(self) -> list[Path]:
        root = self.remote / "uploads"
        return sorted(root.iterdir()) if root.is_dir() else []


class TestUpload(UploadTest):
    def test_local_host_returns_absolute_paths_without_copying(self):
        (self.src / "drop test.txt").write_text("hi")
        (self.src / "folder").mkdir()
        with mock.patch.object(transport, "call", self.no_call):
            env = self.upload("drop test.txt", "folder", "--host", "desk")
            default = self.upload(str(self.src / "drop test.txt"))
        self.assertTrue(env.ok, env.error)
        self.assertEqual(env.data, {"host": "desk", "dir": None,
                                    "paths": [str(self.src / "drop test.txt"), str(self.src / "folder")]})
        self.assertTrue(default.ok, default.error)
        self.assertEqual(default.data["host"], "desk")
        self.assertFalse((self.controller / "uploads").exists())

    def test_local_dry_run_returns_the_plan_shape(self):
        (self.src / "a.txt").write_text("hello")
        (self.src / "folder").mkdir()
        (self.src / "folder" / "b.txt").write_text("xy")
        with mock.patch.object(transport, "call", self.no_call):
            env = self.upload("a.txt", "folder", "--host", "desk", "--dry-run")
        self.assertTrue(env.ok, env.error)
        self.assertEqual(env.data, {"host": "desk", "dir": None, "paths": [], "bytes": 7,
                                    "names": ["a.txt", "folder"]})

    def test_local_dry_run_over_the_limit_is_refused(self):
        (self.src / "big.bin").write_bytes(b"x" * 64)
        with mock.patch.object(uploads, "MAX_BYTES", 32):
            env = self.upload("big.bin", "--host", "desk", "--dry-run")
        self.assertEqual((env.exit_code, env.error["code"]), (6, "upload_too_large"))

    def test_dry_run_text_is_a_readable_plan(self):
        from airship.cli import text
        out = text.RENDERERS["upload"]({"host": "desk", "dir": None, "paths": [], "bytes": 2048,
                                        "names": ["a.txt", "folder"]})
        self.assertEqual(out, "would send 2 files, 2.0 KB to desk\na.txt\nfolder")
        one = text.RENDERERS["upload"]({"host": "desk", "dir": None, "paths": [], "bytes": 5,
                                        "names": ["a.txt"]})
        self.assertEqual(one.splitlines()[0], "would send 1 file, 5 B to desk")
        real = text.RENDERERS["upload"]({"host": "desk", "dir": None, "paths": ["/x/a", "/x/b"]})
        self.assertEqual(real, "/x/a\n/x/b")

    def test_round_trip_through_upload_on_the_host(self):
        (self.src / "drop test.txt").write_text("first")
        proj = self.src / "proj"
        (proj / "sub").mkdir(parents=True)
        (proj / "sub" / "a.py").write_text("print(1)\n")
        (proj / "run.sh").write_text("#!/bin/sh\n")
        (proj / "run.sh").chmod(0o755)
        os.symlink("/etc/hosts", proj / "link")
        (self.src / "other").mkdir()
        (self.src / "other" / "drop test.txt").write_text("second")
        with mock.patch.object(transport, "call", self.fake_call):
            env = self.upload("drop test.txt", "proj", "other/drop test.txt", "--host", "box-a")
        self.assertTrue(env.ok, env.error)
        self.assertEqual(len(self.calls), 1)
        data = env.data
        self.assertEqual(data["host"], "box-a")
        up = Path(data["dir"])
        self.assertEqual(up.parent, self.remote / "uploads")
        self.assertRegex(up.name, r"^\d{8}T\d{6}Z-[0-9a-f]{6}$")
        self.assertEqual(data["paths"], [str(up / "drop test.txt"), str(up / "proj"),
                                         str(up / "drop test (2).txt")])
        self.assertEqual((up / "drop test.txt").read_text(), "first")
        self.assertEqual((up / "drop test (2).txt").read_text(), "second")
        self.assertEqual((up / "proj" / "sub" / "a.py").read_text(), "print(1)\n")
        self.assertTrue(os.access(up / "proj" / "run.sh", os.X_OK))
        self.assertFalse(os.path.lexists(up / "proj" / "link"))
        self.assertEqual(stat.S_IMODE(up.stat().st_mode), 0o700)

    def test_repeated_and_hard_linked_inputs_keep_every_file(self):
        source = self.src / "first.txt"
        source.write_bytes(b"same bytes\n")
        os.link(source, self.src / "second.txt")
        with mock.patch.object(transport, "call", self.fake_call):
            env = self.upload("first.txt", "second.txt", "first.txt", "--host", "box-a")
        self.assertTrue(env.ok, env.error)
        up = Path(env.data["dir"])
        expected = [up / name for name in ("first.txt", "second.txt", "first (2).txt")]
        self.assertEqual(env.data["paths"], list(map(str, expected)))
        for file in expected:
            self.assertEqual(file.read_bytes(), b"same bytes\n")

    def test_directory_upload_keeps_hard_links_and_skips_symbolic_links(self):
        folder = self.src / "folder"
        (folder / "nested").mkdir(parents=True)
        (folder / "first").write_bytes(b"contents")
        os.link(folder / "first", folder / "nested" / "second")
        (folder / "file-link").symlink_to("first")
        (folder / "dir-link").symlink_to("nested", target_is_directory=True)
        (self.src / "folder-link").symlink_to("folder", target_is_directory=True)
        with mock.patch.object(transport, "call", self.fake_call):
            env = self.upload("folder-link", "--host", "box-a")
        self.assertTrue(env.ok, env.error)
        copied = Path(env.data["paths"][0])
        self.assertEqual(copied.name, "folder-link")
        self.assertEqual((copied / "first").read_bytes(), b"contents")
        self.assertEqual((copied / "nested" / "second").read_bytes(), b"contents")
        self.assertFalse((copied / "file-link").exists())
        self.assertFalse((copied / "dir-link").exists())

    def test_missing_source_is_a_usage_error(self):
        (self.src / "here.txt").write_text("x")
        with mock.patch.object(transport, "call", self.no_call):
            env = self.upload("here.txt", "missing file.txt", "--host", "box-a")
        self.assertFalse(env.ok)
        self.assertEqual((env.exit_code, env.error["code"]), (2, "upload_source_missing"))
        self.assertEqual(env.error["details"]["path"], str(self.src / "missing file.txt"))

    def test_unreachable_host(self):
        (self.src / "a.txt").write_text("x")
        fake = FakeTransport()
        fake.down.add("box-a")
        with fake.installed():
            env = self.upload("a.txt", "--host", "box-a")
        self.assertEqual((env.exit_code, env.error["code"]), (7, "unreachable"))

    def test_size_cap_refuses_before_sending(self):
        (self.src / "big.bin").write_bytes(b"x" * 64)
        with mock.patch.object(uploads, "MAX_BYTES", 32), \
                mock.patch.object(transport, "call", self.no_call):
            env = self.upload("big.bin", "--host", "box-a")
        self.assertEqual((env.exit_code, env.error["code"]), (6, "upload_too_large"))
        self.assertEqual(env.error["details"], {"bytes": 64, "limit": 32})

    def test_unknown_host_and_fanout_are_rejected(self):
        (self.src / "a.txt").write_text("x")
        self.assertEqual(self.upload("a.txt", "--host", "nowhere").error["code"], "host_not_found")
        self.assertEqual(self.upload("a.txt", "--host", "all").exit_code, 2)
        self.assertEqual(main.dispatch(["upload"], {"cfg": self.cfg}).exit_code, 2)


class TestReceive(UploadTest):
    def assert_refused(self, payload: bytes, code: str = "invalid_value") -> None:
        env = self.receive(payload)
        self.assertFalse(env.ok, env.data)
        self.assertEqual(env.error["code"], code)
        self.assertEqual(self.upload_dirs(), [], "a refused upload leaves nothing behind")

    def test_unsafe_members_are_rejected(self):
        cases = {
            "absolute": _tar(_info("/tmp/abs-escape")),
            "dotdot": _tar(_info("../escape")),
            "nested dotdot": _tar(_info("ok/../../escape")),
            "symlink": _tar(_info("ok"), _info("link", tarfile.SYMTYPE, linkname="/etc/hosts")),
            "hardlink": _tar(_info("ok"), _info("hard", tarfile.LNKTYPE, linkname="ok")),
            "device": _tar(_info("dev", tarfile.CHRTYPE, devmajor=1, devminor=3)),
            "fifo": _tar(_info("pipe", tarfile.FIFOTYPE)),
            "late escape": _tar(_info("fine.txt"), _info("../late")),
        }
        for label, payload in cases.items():
            with self.subTest(case=label):
                self.assert_refused(payload)
        self.assertFalse((self.remote / "escape").exists())
        self.assertFalse((self.remote / "late").exists())
        self.assertFalse(Path("/tmp/abs-escape").exists())

    def test_member_resolving_outside_through_an_existing_link_is_rejected(self):
        original_mkdir = Path.mkdir

        def mkdir_then_plant(path, *a, **kw):
            original_mkdir(path, *a, **kw)
            if path.parent.name == "uploads" and path.name.endswith("-abcdef"):
                os.symlink(self.root, path / "out")
        with mock.patch.object(uploads.secrets, "token_hex", return_value="abcdef"), \
                mock.patch.object(Path, "mkdir", mkdir_then_plant):
            env = self.receive(_tar(_info("out/planted.txt")))
        self.assertEqual(env.error["code"], "invalid_value")
        self.assertFalse((self.root / "planted.txt").exists())

    def test_garbage_and_empty_streams(self):
        self.assert_refused(b"not a tar stream at all" * 40)
        self.assert_refused(_tar())

    def test_host_side_size_cap(self):
        with mock.patch.object(uploads, "MAX_BYTES", 4):
            self.assert_refused(_tar(_info("big", body=b"0123456789")), "upload_too_large")

    def test_old_upload_dirs_are_swept(self):
        root = self.remote / "uploads"
        root.mkdir()
        now = int(time.time())
        old = time.strftime(uploads._STAMP, time.gmtime(now - 8 * 24 * 3600))
        recent = time.strftime(uploads._STAMP, time.gmtime(now - 3600))
        for name in (f"{old}-aaaaaa", f"{recent}-bbbbbb", "keep-me"):
            (root / name).mkdir()
            (root / name / "f").write_text("x")
        env = self.receive(_tar(_info("new.txt")))
        self.assertTrue(env.ok, env.error)
        names = {p.name for p in self.upload_dirs()}
        self.assertNotIn(f"{old}-aaaaaa", names)
        self.assertIn(f"{recent}-bbbbbb", names)
        self.assertIn("keep-me", names)


if __name__ == "__main__":
    unittest.main()
