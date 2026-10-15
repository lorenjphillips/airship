"""The shim must preserve ssh's shell semantics and binary transport."""
import json
import os
import subprocess
import sys
import unittest

from tests.e2e.harness import Cluster, execute


class HarnessContract(unittest.TestCase):
    def setUp(self):
        self.cluster = Cluster(os.environ.get("AIRSHIP_E2E_FRAMEWORK", "default"))
        self.addCleanup(self.cluster.close)
        self.host = self.cluster.controller
        self.ssh = self.cluster.bin / "ssh"

    def test_nonlogin_shell_does_not_expand_quoted_tilde(self):
        cp = execute([self.ssh, "-o", "BatchMode=yes", "box-b", "printf '%s' '~/.airship/bin/airship'"], env=self.host.env, cwd=self.host.home)
        self.assertEqual(cp.returncode, 0, cp.stderr)
        self.assertEqual(cp.stdout, b"~/.airship/bin/airship")
        cp = execute([self.ssh, "box-c", "printf '%s' \"$HOME\""], env=self.host.env, cwd=self.host.home)
        self.assertEqual(cp.stdout.decode(), str(self.cluster.hosts["box-c"].home))

    def test_binary_bytes_and_controlmaster(self):
        data = bytes(range(256)) * 300
        cp = subprocess.run([self.ssh, "box-b", "cat"], input=data, env=self.host.env,
                            cwd=self.host.home, capture_output=True, timeout=5, start_new_session=True)
        self.assertEqual(cp.returncode, 0, cp.stderr)
        self.assertEqual(cp.stdout, data)
        for operation in ("check", "exit"):
            self.assertEqual(execute([self.ssh, "-S", "unused", "-O", operation, "box-b"], env=self.host.env, cwd=self.host.home).returncode, 0)
        records = [json.loads(line) for line in (self.cluster.root / "ssh.log").read_text().splitlines()]
        self.assertEqual(records[0]["in_bytes"], len(data))
        self.assertEqual(records[0]["out_bytes"], len(data))

    def test_unknown_down_and_cut_faults(self):
        self.assertEqual(execute([self.ssh, "unknown", "true"], env=self.host.env, cwd=self.host.home).returncode, 255)
        (self.cluster.root / "faults/down-box-b").touch()
        self.assertEqual(execute([self.ssh, "box-b", "true"], env=self.host.env, cwd=self.host.home).returncode, 255)
        (self.cluster.root / "faults/cut-box-c").write_text("3")
        cp = execute([self.ssh, "box-c", "printf abcdef"], env=self.host.env, cwd=self.host.home)
        self.assertEqual((cp.returncode, cp.stdout), (255, b"abc"))

    def test_host_environment_does_not_inherit_credentials_or_identity(self):
        forbidden = ("SSH_AUTH_SOCK", "OPENAI_API_KEY", "ANTHROPIC_API_KEY", "TMUX", "TMUX_PANE", "AIRSHIP_UNIT")
        self.assertFalse(set(forbidden) & self.host.env.keys())
        self.assertEqual(len({h.env["AIRSHIP_HOME"] for h in self.cluster.hosts.values()}), 3)
        self.assertEqual(len({h.socket for h in self.cluster.hosts.values()}), 3)
        self.assertTrue(all(h.env["TMUX_TMPDIR"].startswith(str(self.cluster.root)) for h in self.cluster.hosts.values()))
