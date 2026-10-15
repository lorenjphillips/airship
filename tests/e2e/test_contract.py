"""Run every read command from the installed catalog, with closed stdin."""
import os
import unittest

from airship.cli import catalog
from airship import util
from tests.e2e.harness import Cluster


class InstalledCatalog(unittest.TestCase):
    watchdog_seconds = 180

    def test_s15_every_read_command_and_declared_output(self):
        cluster = Cluster(os.environ.get("AIRSHIP_E2E_FRAMEWORK", "default"))
        self.addCleanup(cluster.close)
        cluster.install()
        host = cluster.controller
        host.start()
        decision = host.run(["ask", "--as", "contract", "--question", "Continue?", "--rec", "yes"]).expect()["decision"]["id"]
        samples = {
            "host show": ["box-a"], "host check": ["box-a"],
            "show": ["worker"], "peek": ["worker"], "dialog": ["worker"],
            "wait": ["worker", "--until", "idle"], "decisions get": [decision],
            "move check": ["worker", "--to", "box-b"],
            "move show": ["missing"], "move wait": ["missing"], "_move show": ["missing"],
        }
        read_commands = [row for row in host.run(["commands", "--all"]).expect()["commands"]
                         if row["effects"] == "read"]
        for row in read_commands:
            command = " ".join(row["path"])
            with self.subTest(command=command):
                reply = host.run([*row["path"], *samples.get(command, [])])
                self.assertNotEqual(reply.rc, 1, reply.body.get("error"))
                name = row.get("output_schema")
                if not reply.body["ok"] or not name:
                    continue
                doc = catalog.load_schema(name)
                key = "data_" + "_".join(row["path"])
                self.assertIn(key, doc.get("$defs", {}), command)
                errors = util.schema_errors({"$ref": "#/$defs/" + key}, reply.data, root=doc)
                self.assertFalse(errors, f"{command}: {errors}")
