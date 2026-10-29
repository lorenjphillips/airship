"""Exercise the real shell installer against local, checksum-verified artifacts."""
import functools
import hashlib
import http.server
import importlib.util
import json
import os
from pathlib import Path
import shlex
import shutil
import socketserver
import ssl
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
_spec = importlib.util.spec_from_file_location("airship_test_builder", ROOT / "packaging/build_zipapp.py")
_builder = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_builder)


class _LoopbackHTTPServer(http.server.ThreadingHTTPServer):
    def server_bind(self):
        # HTTPServer.server_bind does reverse DNS, which can hang on hosted macOS.
        socketserver.TCPServer.server_bind(self)
        self.server_name = "127.0.0.1"
        self.server_port = self.server_address[1]


class _QuietHandler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass


class TestBootstrap(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.artifacts = tempfile.TemporaryDirectory(prefix="airship-artifacts-")
        cls.release = Path(cls.artifacts.name)
        _builder.build(cls.release / "airship.pyz")

    @classmethod
    def tearDownClass(cls):
        cls.artifacts.cleanup()

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="airship-installer-")
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.localbin = self.root / ".local/bin"
        self.localbin.mkdir(parents=True)
        # Any identity probe sees only this inert tmux; no real tmux server is touched.
        (self.localbin / "tmux").write_text("#!/bin/sh\nexit 1\n")
        (self.localbin / "tmux").chmod(0o755)
        self.env = {k: v for k, v in os.environ.items() if not k.startswith("AIRSHIP_") and k not in ("TMUX", "TMUX_PANE")}
        self.env.update(HOME=str(self.root), AIRSHIP_HOME=str(self.root / "state"), AIRSHIP_TEST="1",
                        AIRSHIP_TEST_NO_SERVICES="1",
                        PATH=str(self.localbin) + os.pathsep + self.env["PATH"])

    def run_installer(self, *args):
        return subprocess.run(["/bin/sh", str(ROOT / "install.sh"), "--from", str(self.release), "--python", sys.executable, *args],
                              cwd="/", env=self.env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30)

    def test_install_verified_archive_runs_from_any_cwd_with_closed_stdin(self):
        cp = self.run_installer("--no-init")
        self.assertEqual(cp.returncode, 0, cp.stderr)
        archive = self.root / "state/lib/airship.pyz"
        self.assertEqual(archive.read_bytes(), (self.release / "airship.pyz").read_bytes())
        self.assertEqual((self.root / "state").stat().st_mode & 0o777, 0o700)
        wrapper = self.root / "state/bin/airship"
        self.assertTrue(wrapper.read_text().startswith("#!/bin/sh\nexec " + str(Path(sys.executable).resolve())))
        result = subprocess.run([str(wrapper), "version", "--json"], env=self.env, cwd="/", stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=15)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(json.loads(result.stdout)["ok"])
        link = self.localbin / "airship"
        self.assertTrue(link.is_symlink())
        record = json.loads((self.root / "state/install.json").read_text())
        self.assertEqual(record["outside"][0]["target"], str(wrapper))
        self.assertFalse(list(self.root.glob(".*rc")))

    def test_default_initialization_with_no_scheduler(self):
        cp = self.run_installer("--no-scheduler")
        self.assertEqual(cp.returncode, 0, cp.stderr)
        home = self.root / "state"
        self.assertTrue((home / "config.json").exists())
        self.assertTrue((home / "host.json").exists())
        self.assertTrue(json.loads((home / "install.json").read_text())["initialized"])
        self.assertEqual(json.loads((home / "host.json").read_text())["host"]["permissions"]["mode"], "ask")
        self.assertFalse((self.root / "Library").exists())

    def test_empty_home_override_uses_default_without_overwriting_cwd_files(self):
        binary = self.root / "bin/airship"
        binary.parent.mkdir()
        binary.write_text("user binary")
        env = {**self.env, "AIRSHIP_HOME": ""}
        cp = subprocess.run(["/bin/sh", str(ROOT / "install.sh"), "--from", str(self.release),
                             "--python", sys.executable, "--no-scheduler"], cwd=self.root, env=env,
                            stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30)
        self.assertEqual(cp.returncode, 0, cp.stderr)
        self.assertEqual(binary.read_text(), "user binary")
        home = self.root / ".airship"
        self.assertTrue((home / "bin/airship").is_file())
        self.assertEqual((home / "lib/airship.pyz").read_bytes(), (self.release / "airship.pyz").read_bytes())
        self.assertTrue(json.loads((home / "install.json").read_text())["initialized"])

    def test_bad_checksum_leaves_existing_install_untouched(self):
        release = self.root / "bad-release"
        release.mkdir()
        (release / "airship.pyz").write_bytes(b"tampered")
        (release / "SHA256SUMS").write_text("0" * 64 + "  airship.pyz\n")
        self.release = release
        original = self.root / "state/lib/airship.pyz"
        original.parent.mkdir(parents=True)
        original.write_bytes(b"existing")
        cp = self.run_installer("--no-init")
        self.assertNotEqual(cp.returncode, 0)
        self.assertIn("checksum", cp.stderr)
        self.assertEqual(original.read_bytes(), b"existing")
        self.assertFalse((self.root / "state/bin").exists())

    def test_worker_upgrade_preserves_pushed_settings_and_controller_only_writes(self):
        from airship import config, inventory
        cfg = config.Config(raw={"self": "desk", "framework": "none", "hosts": {
            "desk": {"label": "Control desk"}, "box": {"ssh": "box", "permissions": {"mode": "auto"}}}})
        doc = inventory.host_doc(cfg, "box")
        host = self.root / "state/host.json"
        host.parent.mkdir(parents=True)
        original = json.dumps(doc).encode()
        host.write_bytes(original)
        cp = self.run_installer("--no-scheduler")
        self.assertEqual(cp.returncode, 0, cp.stderr)
        self.assertFalse((host.parent / "config.json").exists())
        self.assertEqual(host.read_bytes(), original)
        self.assertTrue(json.loads((host.parent / "install.json").read_text())["initialized"])
        for argv in (("config", "set", "framework", "default"),
                     ("init", "--no-scheduler"),
                     ("init", "--host-mode", "--no-scheduler", "--permissions", "ask")):
            result = subprocess.run([str(host.parent / "bin/airship"), *argv, "--json"],
                                    env=self.env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=15)
            self.assertEqual(result.returncode, 6, result.stdout + result.stderr)
            error = json.loads(result.stdout)["error"]
            self.assertEqual(error["code"], "not_controller")
            self.assertIn("Control desk (desk)", error["hint"])
            self.assertIn("no inbound SSH route", error["hint"])
            self.assertEqual(host.read_bytes(), original)

    def test_existing_user_binary_is_preserved(self):
        binary = self.localbin / "airship"
        binary.write_text("user binary")
        cp = self.run_installer("--no-init")
        self.assertEqual(cp.returncode, 0, cp.stderr)
        self.assertEqual(binary.read_text(), "user binary")
        self.assertFalse(binary.is_symlink())
        self.assertFalse((self.root / "state/install.json").exists())

    def test_interpreter_stub_output_is_not_accepted(self):
        fake = self.root / "python"
        fake.write_text("#!/bin/sh\necho Python 9.9\n")
        fake.chmod(0o755)
        cp = subprocess.run(["/bin/sh", str(ROOT / "install.sh"), "--from", str(self.release), "--python", str(fake), "--no-init"],
                            env=self.env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=10)
        self.assertNotEqual(cp.returncode, 0)
        self.assertFalse((self.root / "state").exists())

    def test_help_names_the_default_release_and_option_errors_are_explicit(self):
        cp = subprocess.run(["/bin/sh", str(ROOT / "install.sh"), "--help"], env=self.env, stdin=subprocess.DEVNULL,
                            capture_output=True, text=True, timeout=10)
        self.assertEqual(cp.returncode, 0, cp.stderr)
        self.assertIn("Usage: install.sh [--from RELEASE_DIR_OR_HTTPS_URL]", cp.stdout)
        self.assertIn("https://github.com/marker-ai/airship/releases/latest/download", cp.stdout)
        script = (ROOT / "install.sh").read_text()
        self.assertIn("release=${AIRSHIP_RELEASE_URL:-$default_release}", script)
        cases = {("--from",): (2, "--from needs a value"),
                 ("--from", str(self.root / "nowhere"), "--no-init"): (1, "No release directory at"),
                 ("--from", str(self.root), "--no-init"): (1, "needs airship.pyz and SHA256SUMS"),
                 ("--from", "http://localhost/x", "--no-init"): (2, "must use HTTPS"),
                 ("--bogus",): (2, "Unknown installer option")}
        for argv, (code, message) in cases.items():
            with self.subTest(argv=argv):
                cp = subprocess.run(["/bin/sh", str(ROOT / "install.sh"), *argv], env=self.env, stdin=subprocess.DEVNULL,
                                    capture_output=True, text=True, timeout=10)
                self.assertEqual(cp.returncode, code, cp.stderr)
                self.assertIn(message, cp.stderr)
        self.assertFalse((self.root / "state").exists())

    def test_https_release_needs_curl(self):
        shim = self.root / "nocurl"
        shim.mkdir()
        for tool in ("sh", "uname", "mktemp", "rm"):
            (shim / tool).symlink_to(shutil.which(tool))
        env = {**self.env, "PATH": str(shim), "AIRSHIP_RELEASE_URL": "https://localhost:9/none"}
        cp = subprocess.run(["/bin/sh", str(ROOT / "install.sh"), "--python", sys.executable, "--no-init"], env=env,
                            stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=10)
        self.assertEqual(cp.returncode, 1, cp.stderr)
        self.assertIn("curl is required", cp.stderr)
        self.assertFalse((self.root / "state").exists())

    def _https_server(self, directory):
        certs = self.root / "certs"
        certs.mkdir(exist_ok=True)
        if not (certs / "cert.pem").exists():
            self._mint(certs)
        handler = functools.partial(_QuietHandler, directory=str(directory))
        with mock.patch("socket.getfqdn", side_effect=AssertionError("local HTTPS must not resolve DNS")):
            httpd = _LoopbackHTTPServer(("127.0.0.1", 0), handler)
        self.addCleanup(httpd.server_close)
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(str(certs / "cert.pem"), str(certs / "key.pem"))
        httpd.socket = context.wrap_socket(httpd.socket, server_side=True)
        thread = threading.Thread(target=httpd.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(thread.join, 5)
        self.addCleanup(httpd.shutdown)
        return f"https://127.0.0.1:{httpd.server_address[1]}", str(certs / "cert.pem")

    def _mint(self, certs):
        cp = subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-subj", "/CN=localhost",
                             "-addext", "subjectAltName=DNS:localhost,IP:127.0.0.1", "-keyout", str(certs / "key.pem"),
                             "-out", str(certs / "cert.pem")], stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60)
        if cp.returncode:
            self.skipTest("openssl cannot mint a local certificate: " + cp.stderr.strip())

    @unittest.skipUnless(shutil.which("curl") and shutil.which("openssl"), "needs curl and openssl")
    def test_https_release_url_is_downloaded_and_verified(self):
        base, ca = self._https_server(self.release)
        # Exercise real curl with an explicit private trust anchor on every TLS backend.
        # Ignore user curlrc/proxies and bound network waits; never change a system keychain.
        curl = shutil.which("curl")
        shim = self.localbin / "curl"
        shim.write_text("#!/bin/sh\nexec " + shlex.join([
            curl, "--disable", "--cacert", ca, "--noproxy", "*",
            "--connect-timeout", "5", "--max-time", "10",
        ]) + ' "$@"\n')
        shim.chmod(0o755)
        env = {**self.env, "AIRSHIP_RELEASE_URL": base}
        cp = subprocess.run(["/bin/sh", str(ROOT / "install.sh"), "--python", sys.executable, "--no-init"], env=env,
                            stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60)
        self.assertEqual(cp.returncode, 0, cp.stderr)
        self.assertIn("Installed " + str(self.root / "state/bin/airship"), cp.stdout)
        self.assertIn("python: ", cp.stdout)
        self.assertEqual((self.root / "state/lib/airship.pyz").read_bytes(), (self.release / "airship.pyz").read_bytes())
        # A missing release (404) names the URL instead of surfacing a raw curl error.
        env["AIRSHIP_HOME"] = str(self.root / "second")
        env["AIRSHIP_RELEASE_URL"] = base + "/missing"
        cp = subprocess.run(["/bin/sh", str(ROOT / "install.sh"), "--python", sys.executable, "--no-init"], env=env,
                            stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60)
        self.assertEqual(cp.returncode, 1)
        self.assertIn(f"Could not download {base}/missing/airship.pyz", cp.stderr)
        self.assertFalse((self.root / "second").exists())
        # A tampered SHA256SUMS served over HTTPS installs nothing.
        bad = self.root / "bad-release"
        bad.mkdir()
        shutil.copy(self.release / "airship.pyz", bad / "airship.pyz")
        (bad / "SHA256SUMS").write_text("0" * 64 + "  airship.pyz\n")
        base, ca = self._https_server(bad)
        env.update(AIRSHIP_RELEASE_URL=base, AIRSHIP_HOME=str(self.root / "third"))
        cp = subprocess.run(["/bin/sh", str(ROOT / "install.sh"), "--python", sys.executable, "--no-init"], env=env,
                            stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60)
        self.assertNotEqual(cp.returncode, 0)
        self.assertIn("checksum verification failed", cp.stderr)
        self.assertFalse((self.root / "third").exists())

    def test_formula_is_agentairship_and_has_no_install_side_effects(self):
        formula = (ROOT / "packaging/homebrew/agentairship.rb.in").read_text()
        self.assertIn("class Agentairship", formula)
        self.assertIn('depends_on "python@3.12"', formula)
        self.assertIn('sha256 "@SHA256@"', formula)
        self.assertNotIn("system", formula)
