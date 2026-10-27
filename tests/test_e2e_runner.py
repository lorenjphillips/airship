"""Release failures retain their evidence across subsequent matrix runs."""
import contextlib
import io
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import unittest
from unittest import mock

from tests.e2e import run
from tests.e2e import harness


class E2EBudgetTests(unittest.TestCase):
    FRAMEWORKS = ["default", "none", "deleted"]

    def test_defaults(self):
        self.assertEqual(run.parse_budget({}, self.FRAMEWORKS), (850, 3))

    def test_valid_values(self):
        env = {"AIRSHIP_E2E_TIMEOUT": "1500", "AIRSHIP_E2E_JOBS": "2"}
        self.assertEqual(run.parse_budget(env, self.FRAMEWORKS), (1500, 2))

    def test_jobs_capped_at_framework_count(self):
        self.assertEqual(run.parse_budget({"AIRSHIP_E2E_JOBS": "9"}, ["none"]), (850, 1))

    def test_invalid_values(self):
        for name in ("AIRSHIP_E2E_TIMEOUT", "AIRSHIP_E2E_JOBS"):
            for bad in ("0", "-5", "abc", "1.5"):
                with self.assertRaises(ValueError, msg=(name, bad)):
                    run.parse_budget({name: bad}, self.FRAMEWORKS)

    def test_main_rejects_invalid_budget_with_exit_2(self):
        err = io.StringIO()
        with mock.patch.dict(os.environ, AIRSHIP_E2E_TIMEOUT="nope"), \
                mock.patch.object(run.subprocess, "run") as sub, \
                contextlib.redirect_stderr(err):
            self.assertEqual(run.main(), 2)
        sub.assert_not_called()
        self.assertIn("AIRSHIP_E2E_TIMEOUT", err.getvalue())

    def test_timeout_message_names_budget(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            output = io.StringIO()
            boom = subprocess.TimeoutExpired("x", 7)
            with mock.patch.object(run, "__file__", str(root / "tests/e2e/run.py")), \
                    mock.patch.dict(os.environ, AIRSHIP_E2E_FRAMEWORK="none", AIRSHIP_E2E_TIMEOUT="7"), \
                    mock.patch.object(run.subprocess, "run", side_effect=boom) as sub, \
                    contextlib.redirect_stdout(output):
                self.assertEqual(run.main(), 1)
            self.assertEqual(sub.call_args.kwargs["timeout"], 7)
            self.assertIn("exceeded the 7s budget", output.getvalue())


class E2ERunnerTests(unittest.TestCase):
    def test_teardown_finds_new_jobs_and_preserves_reused_pids(self):
        with self.assertRaises(AssertionError):
            harness.stop_helpers(Path("/tmp"))
        root = Path("/tmp/at-fixture")
        def row(pid, ppid, start, args):
            return {"pid": pid, "ppid": ppid, "start": start, "args": args}
        driver = row(100, 1, 1, str(root / "bin/driver"))
        child = row(101, 100, 1, "worker")
        orphan = row(101, 1, 1, "worker")
        job = row(102, 1, 2, str(root / "bin/job"))
        reused = row(101, 1, 999, "unrelated")
        other = row(200, 1, 1, "unrelated")
        snapshots = [[driver, child, other], [driver, child, job, other],
                     [orphan, job, other], [reused, job, other], [reused, other]]
        with mock.patch.object(harness.procs, "proc_table", side_effect=snapshots), \
                mock.patch.object(harness.procs, "pid_alive", return_value=True), \
                mock.patch.object(harness.os, "kill") as kill, \
                mock.patch.object(harness.time, "sleep"):
            harness.stop_helpers(root)
        self.assertEqual(kill.call_args_list, [mock.call(100, signal.SIGTERM),
                                              mock.call(101, signal.SIGTERM),
                                              mock.call(102, signal.SIGKILL)])

    def test_retains_runs_and_reports_failed_test(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            output = io.StringIO()

            def child(argv, **kwargs):
                env = kwargs["env"]
                out = Path(env["AIRSHIP_E2E_OUT"])
                self.assertEqual(out, Path(kwargs["stdout"].name).parent)
                (out / "default.jsonl").write_text('evidence\n')
                kwargs["stdout"].write("FAIL: test_delivery (tests.e2e.Example)\n")
                return subprocess.CompletedProcess(argv, 1)

            with mock.patch.object(run, "__file__", str(root / "tests/e2e/run.py")), \
                    mock.patch.dict(os.environ, AIRSHIP_E2E_FRAMEWORK="default"), \
                    mock.patch.object(run.subprocess, "run", side_effect=child), \
                    contextlib.redirect_stdout(output):
                self.assertEqual(run.main(), 1)
                first = (root / "tests/e2e/out/latest").resolve()
                self.assertEqual(run.main(), 1)
                latest = (root / "tests/e2e/out/latest").resolve()
            self.assertNotEqual(first, latest)
            self.assertEqual((first / "default.jsonl").read_text(), 'evidence\n')
            self.assertIn("FAIL: test_delivery (tests.e2e.Example)", output.getvalue())
            self.assertIn(str(first.relative_to(root) / "default.log"), output.getvalue())

    def test_timeout_reports_retained_log(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            output = io.StringIO()
            with mock.patch.object(run, "__file__", str(root / "tests/e2e/run.py")), \
                    mock.patch.dict(os.environ, AIRSHIP_E2E_FRAMEWORK="none"), \
                    mock.patch.object(run.subprocess, "run", side_effect=subprocess.TimeoutExpired("test", 850)), \
                    contextlib.redirect_stdout(output):
                self.assertEqual(run.main(), 1)
            log = (root / "tests/e2e/out/latest/none.log").resolve()
            self.assertTrue(log.is_file())
            self.assertIn(str(log.relative_to(root)), output.getvalue())
