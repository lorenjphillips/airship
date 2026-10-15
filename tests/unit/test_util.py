import os
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

from airship import util
from airship.errors import AirshipError
from tests.fakes import FakeClock


class TestRun(unittest.TestCase):
    def test_ok_and_failures(self):
        p = util.run([sys.executable, "-c", "print('hi')"])
        self.assertEqual((p.rc, p.out.strip(), p.ok), (0, "hi", True))
        p = util.run(["/nonexistent/prog"])
        self.assertEqual(p.rc, 127)
        p = util.run([sys.executable, "-c", "import time; time.sleep(5)"], timeout=0.2)
        self.assertEqual(p.rc, 124)

    def test_stdin_is_closed_unless_input(self):
        p = util.run([sys.executable, "-c", "import sys; print(repr(sys.stdin.read()))"])
        self.assertEqual(p.out.strip(), "''")
        p = util.run([sys.executable, "-c", "import sys; print(sys.stdin.read())"], input="abc")
        self.assertEqual(p.out.strip(), "abc")

    def test_runner_seam(self):
        calls = []
        prev = util.set_runner(lambda argv, **kw: calls.append(argv) or util.Proc(0, "x", ""))
        try:
            self.assertEqual(util.run(["tmux", "ls"]).out, "x")
        finally:
            util.set_runner(prev)
        self.assertEqual(calls, [["tmux", "ls"]])

    def test_run_to_and_spawn_detached(self):
        with tempfile.TemporaryDirectory() as d:
            log = Path(d) / "out.log"
            self.assertEqual(util.run_to([sys.executable, "-c", "print('a')"], log), 0)
            self.assertEqual(log.read_text().strip(), "a")
            marker = Path(d) / "marker"
            pid = util.spawn_detached([sys.executable, "-c",
                                       f"open({str(marker)!r}, 'w').write('done')"],
                                      Path(d) / "helper.log", cwd=d)
            self.assertGreater(pid, 0)
            for _ in range(100):
                if marker.exists():
                    break
                time.sleep(0.05)
            self.assertEqual(marker.read_text(), "done")


class TestClock(unittest.TestCase):
    def test_fake_clock_seam(self):
        c = FakeClock(start=1000)
        with c.installed():
            self.assertEqual(util.now(), 1000)
            util.sleep(30)
            self.assertEqual(util.now(), 1030)
        self.assertGreater(util.now(), 1_700_000_000)


class TestParsing(unittest.TestCase):
    def test_parse_tokens(self):
        self.assertEqual(util.parse_tokens("350k"), ("tokens", 350_000))
        self.assertEqual(util.parse_tokens("350000"), ("tokens", 350_000))
        self.assertEqual(util.parse_tokens("1m"), ("tokens", 1_000_000))
        self.assertEqual(util.parse_tokens("1.5M"), ("tokens", 1_500_000))
        self.assertEqual(util.parse_tokens("70%"), ("pct", 70.0))
        self.assertEqual(util.parse_tokens("0.7"), ("pct", 70.0))
        self.assertEqual(util.parse_tokens(350000), ("tokens", 350_000))
        for bad in ("", "abc", "0", "-5", "150%", "0%", True):
            with self.assertRaises(AirshipError) as cm:
                util.parse_tokens(bad)
            self.assertEqual(cm.exception.code, "invalid_ctx_limit")

    def test_parse_duration(self):
        self.assertEqual(util.parse_duration("90"), 90)
        self.assertEqual(util.parse_duration("5m"), 300)
        self.assertEqual(util.parse_duration("2h"), 7200)
        self.assertEqual(util.parse_duration(3), 3)
        with self.assertRaises(AirshipError):
            util.parse_duration("soon")

    def test_text_helpers(self):
        self.assertEqual(util.one_line("a\n  b\tc"), "a b c")
        self.assertEqual(util.one_line("x" * 10, 5), "xxxx…")
        self.assertEqual(util.safe_name("my repo/fix #42!"), "my-repo-fix-42")
        self.assertEqual(util.safe_name("---"), "unit")
        self.assertEqual(len(util.safe_name("a" * 99)), 40)
        self.assertEqual(util.slugify("Fix Login Test"), "fix-login-test")

    def test_time_helpers(self):
        self.assertEqual(util.iso_epoch("1970-01-01T00:01:00Z"), 60)
        self.assertEqual(util.iso_epoch("1970-01-01T01:00:00+01:00"), 0)
        self.assertIsNone(util.iso_epoch("nope"))
        self.assertEqual(util.ago(100, 103), "now")
        self.assertEqual(util.ago(100, 160), "1m")
        self.assertEqual(util.ago(0, 7200), "2h")
        self.assertEqual(util.ago(0, 3 * 86400), "3d")
        self.assertEqual(util.ago(None), "")

    def test_version_tuple(self):
        self.assertEqual(util.version_tuple("tmux 3.5a"), (3, 5))
        self.assertEqual(util.version_tuple("1.0.0.dev0"), (1, 0, 0))
        self.assertEqual(util.version_tuple(""), ())
        self.assertGreaterEqual(util.version_tuple("tmux 3.10"), (3, 2))


class TestDigests(unittest.TestCase):
    def test_path_digest(self):
        with tempfile.TemporaryDirectory() as d:
            f = Path(d) / "f"
            f.write_text("x")
            os.chmod(f, 0o644)
            d1 = util.path_digest(f)
            self.assertTrue(d1.startswith("sha256:") and d1.endswith(":644"))
            os.chmod(f, 0o755)
            self.assertNotEqual(util.path_digest(f), d1)
            link = Path(d) / "l"
            link.symlink_to("f")
            self.assertEqual(util.path_digest(link), "link:f")
            self.assertEqual(util.path_digest(Path(d) / "missing"), "missing")
            self.assertTrue(util.path_digest(d).startswith("dir:"))
            self.assertEqual(util.sha256_file(f), util.sha256_bytes(b"x"))

    def test_tail_text(self):
        with tempfile.TemporaryDirectory() as d:
            f = Path(d) / "log"
            f.write_text("\n".join(str(i) for i in range(100)))
            self.assertEqual(util.tail_text(f, 3), "97\n98\n99")
            self.assertEqual(util.tail_text(Path(d) / "none"), "")


class TestLog(unittest.TestCase):
    def test_log_never_raises_and_writes(self):
        with tempfile.TemporaryDirectory() as d, mock.patch.dict(os.environ, {"AIRSHIP_HOME": d}):
            util.log("hello")
            self.assertIn("hello", (Path(d) / "logs" / "airship.log").read_text())
        with mock.patch.dict(os.environ, {"AIRSHIP_HOME": "/dev/null/nope"}):
            util.log("cannot write")  # no exception


class TestSchemaErrors(unittest.TestCase):
    def test_subset(self):
        schema = {"type": "object", "required": ["a"], "properties": {
            "a": {"type": "integer", "minimum": 1}, "b": {"$ref": "#/$defs/s"},
            "c": {"anyOf": [{"type": "null"}, {"type": "string"}]},
            "d": {"type": "array", "items": {"enum": ["x", "y"]}}},
            "$defs": {"s": {"type": "string", "pattern": "^d-"}}}
        self.assertEqual(util.schema_errors(schema, {"a": 1, "b": "d-1", "c": None, "d": ["x"]}), [])
        errs = util.schema_errors(schema, {"b": "x", "c": 3, "d": ["z"], "a": 0})
        self.assertEqual(len(errs), 4)
        self.assertTrue(util.schema_errors(schema, {"a": True}))
