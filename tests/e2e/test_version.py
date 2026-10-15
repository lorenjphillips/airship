"""Version skew is checked through installed wrappers and the ssh shim."""
import os
from pathlib import Path
import unittest

from tests.e2e.harness import Cluster, REPO, execute


class VersionGate(unittest.TestCase):
    watchdog_seconds = 90

    def test_s13_mesh_minor_warn_major_fail(self):
        cluster = Cluster(os.environ.get("AIRSHIP_E2E_FRAMEWORK", "default"))
        self.addCleanup(cluster.close)
        cluster.install()
        for name, version in (("box-b", "1.1.0"), ("box-c", "2.0.0")):
            host = cluster.hosts[name]
            result = execute([__import__("sys").executable, REPO / "packaging/build_zipapp.py", "--version-override", version,
                              "--out", host.airship / "lib/airship.pyz"], env=host.env, cwd=REPO)
            self.assertEqual(result.returncode, 0, result.stderr)
        # A major skew fails the verdict, so doctor exits 6 while still returning every check.
        report = cluster.controller.run(["doctor", "--mesh"]).expect(6, "requirement_missing")
        self.assertEqual(report["verdict"], "fail")
        checks = {row["id"]: row for row in report["checks"]}
        for name, level in (("box-b", "warn"), ("box-c", "fail")):
            self.assertEqual(checks[f"mesh.{name}.version"]["level"], level)
            self.assertEqual(checks[f"mesh.{name}.version"]["remedy"], f"airship host deploy {name}")
        cluster.controller.start()
        report = cluster.controller.run(["move", "check", "worker", "--to", "box-c"]).expect()
        self.assertTrue(any(c["id"] == "dest.version" and c["level"] == "fail" for c in report["checks"]))
