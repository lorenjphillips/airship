"""Hand-started fake runtimes on disposable sockets retain context policy."""
import tests

import json
import shlex
import sys
import unittest

from tests.e2e.harness import Cluster, eventually


class TestAdoptContextSockets(unittest.TestCase):
    watchdog_seconds = 180

    def test_hand_started_adoption_context_policy(self):
        cluster = Cluster("none")
        self.addCleanup(cluster.close)
        cluster.install()
        host = cluster.controller
        for runtime in ("stub", "claude"):
            for mode in ("in-place", "reparent"):
                with self.subTest(runtime=runtime, mode=mode):
                    name = runtime + "-" + mode
                    argv = ([sys.executable, str(host.airship / "lib/airship.pyz"), "_stub-tui"]
                            if runtime == "stub" else [str(cluster.bin / "claude")])
                    command = shlex.join(["env", "AIRSHIP_UNIT=" + name, *argv])
                    pane = host.tmux("new-session", "-d", "-P", "-F", "#{pane_id}",
                                     "-s", name, "-c", str(host.home), command, foreign=True)
                    self.assertEqual(pane.returncode, 0, pane.stderr)
                    eventually(lambda: host.read(f"units/{name}/stub-state.json"))
                    ref = host.foreign_socket + ":" + pane.stdout.decode().strip()
                    flags = ["--role", "orchestrator"] if mode == "reparent" else []
                    host.run(["adopt", ref, "--as", name, "--" + mode, *flags]).expect()
                    host.run(["wait", name, "--until", "ready", "--timeout", "15s"]).expect()
                    before = host.read(f"state/{name}.json")
                    spec = host.read(f"units/{name}/spec.json")
                    self.assertEqual((before["ctx_window"], before["ctx_limit"], before["ctx_limit_source"]),
                                     (200000, 140000, "derived:70%"))
                    self.assertEqual((spec["ctx_limit"], spec["ctx_limit_source"]), (140000, "derived:70%"))
                    if mode == "reparent":
                        payload = json.dumps({"context_window": {"context_window_size": 1000000}})
                        host.run(["send", name, "--text", "@usage " + payload + "\n@tokens 175476"]).expect()
                        eventually(lambda: (host.read(f"state/{name}.json").get("context_snapshot") or {}).get("window") == 1000000)
                        host.run(["wait", name, "--until", "ready", "--timeout", "15s"]).expect()
                    else:
                        # An in-place pane has no installed statusline collector;
                        # inject its later session observation as synthetic native data.
                        path = host.airship / f"state/{name}.json"
                        before["context_snapshot"] = {"session_id": before["session_id"], "window": 1000000}
                        path.write_text(json.dumps(before))
                    host.run(["tick", "--fast"]).expect()
                    after = host.read(f"state/{name}.json")
                    self.assertEqual((after["ctx_window"], after["ctx_limit"], after["ctx_limit_source"]),
                                     (1000000, 700000, "derived:70%"))
                    self.assertEqual(after["pane_pid"], before["pane_pid"])
                    self.assertFalse(after.get("phase"))
                    self.assertFalse(any("/clear" in text for text in host.received(name)))
