"""Raw client PTY -> disposable tmux -> raw inner program; no runtime or real socket."""
from tests import bootstrap  # noqa: F401

import fcntl
import os
from pathlib import Path
import pty
import select
import shlex
import shutil
import struct
import subprocess
import sys
import tempfile
import termios
import time
import unittest

from airship.host import server, tmux


@unittest.skipUnless(shutil.which("tmux") and shutil.which("tic"), "tmux and tic required")
class TerminalReturn(unittest.TestCase):
    def test_client_bytes_reach_raw_program(self):
        with tempfile.TemporaryDirectory(prefix="airship-return-", dir="/tmp") as directory:
            root = Path(directory)
            socket = str(root / "socket")
            env = {**os.environ, "TERM": "xterm-ghostty", "TERMINFO": str(root / "terminfo"),
                   "HOME": directory, "TMUX": "", "TMUX_PANE": ""}
            source = Path(__file__).resolve().parents[2] / "airship/data/xterm-ghostty.terminfo"
            subprocess.run(["tic", "-x", "-o", env["TERMINFO"], str(source)], env=env,
                           stdin=subprocess.DEVNULL, capture_output=True, check=True, timeout=5)

            def invoke(*args):
                return subprocess.run(["tmux", "-S", socket, "-f", "/dev/null", *args], env=env,
                                      stdin=subprocess.DEVNULL, capture_output=True, check=True, timeout=5).stdout

            logger = root / "logger.py"
            logger.write_text('import os,sys,tty\n'
                              'tty.setraw(0)\n'
                              'os.write(1,sys.argv[2].encode())\n'
                              'open(sys.argv[1]+".ready","w").close()\n'
                              'f=open(sys.argv[1],"ab",buffering=0)\n'
                              'while True: f.write(os.read(0,4096))\n')
            invoke("new-session", "-d", "-s", "probe", "sleep 120")
            try:
                server._configure(tmux.ForeignServer("probe", socket))
                invoke("set-option", "-g", "default-shell", "/bin/sh")
                # "always" was added after 3.2, the minimum supported tmux release.
                modes = ("off", "on", "always") if tmux.version() >= (3, 3) else ("off", "on")
                for mode in modes:
                    invoke("set-option", "-s", "extended-keys", mode)
                    if mode != "off":
                        invoke("set-option", "-as", "terminal-features", ",xterm*:extkeys")
                    for protocol, request in (("legacy", ""), ("kitty1", "\x1b[>1u"),
                                              ("kitty31", "\x1b[>31u"), ("mok2", "\x1b[>4;2m")):
                        log = root / (mode + "-" + protocol)
                        invoke("respawn-pane", "-k", "-t", "probe",
                               shlex.join([sys.executable, str(logger), str(log), request]))
                        deadline = time.monotonic() + 3
                        while not Path(str(log) + ".ready").exists():
                            self.assertLess(time.monotonic(), deadline, "raw logger did not start")
                            time.sleep(.01)
                        master, slave = pty.openpty()
                        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 100, 0, 0))

                        def controlling_terminal():
                            os.setsid()
                            fcntl.ioctl(0, termios.TIOCSCTTY, 0)

                        client = subprocess.Popen(["tmux", "-S", socket, "attach-session", "-t", "probe"],
                                                  stdin=slave, stdout=slave, stderr=slave,
                                                  env=env, preexec_fn=controlling_terminal)
                        os.close(slave)
                        try:
                            def drain():
                                while select.select([master], [], [], 0)[0]:
                                    self.assertTrue(os.read(master, 65536), "tmux client closed")

                            time.sleep(.15)
                            drain()
                            self.assertIsNone(client.poll())
                            results = []
                            for label, data in (("CR", b"\r"), ("CSIu", b"\x1b[13u"),
                                                ("CSIu1", b"\x1b[13;1u"), ("keypad", b"\x1b[57414u"),
                                                ("press", b"\x1b[13;1:1u"), ("release", b"\x1b[13;1:3u"),
                                                ("MOK", b"\x1b[27;1;13~"), ("shift", b"\x1b[13;2u"),
                                                ("ESC-CR", b"\x1b\r")):
                                offset = log.stat().st_size if log.exists() else 0
                                os.write(master, data)
                                time.sleep(.08)
                                drain()
                                received = log.read_bytes()[offset:] if log.exists() else b""
                                results.append(label + "=" + received.hex())
                                if label in ("CR", "CSIu1", "MOK"):
                                    self.assertEqual(received, b"\r", (mode, protocol, label))
                            print(mode, protocol, " ".join(results), flush=True)
                        finally:
                            client.terminate()
                            client.wait(timeout=3)
                            os.close(master)
            finally:
                invoke("kill-session", "-t", "probe")
