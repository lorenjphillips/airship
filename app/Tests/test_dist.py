"""Distribution checks: the staged bundle carries the matching CLI, and the Homebrew templates render.

    python3 app/Tests/test_dist.py -v

The bundle tests use `AIRSHIP_STAGED_APP` (a bundle from `app/build.sh --stage`) when set; otherwise,
with a Swift toolchain and Python 3.12 present, they stage one into a temporary directory (a release
build, so the first run is slow). They never install anything or touch ~/Applications.
"""
from __future__ import annotations

import hashlib
import importlib.util
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))

try:
    from .native_sources import activity_labels
except ImportError:
    from native_sources import activity_labels


def _load_render():
    # By path: a site-packages `packaging` distribution would shadow the repo's namespace directory.
    spec = importlib.util.spec_from_file_location("airship_homebrew_render", ROOT / "packaging/homebrew/render.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


render = _load_render()

APP = ROOT / "app"
BUNDLE_ID = "party.airship.app"
CLI_FILES = ("airship.pyz", "SHA256SUMS", "install.sh")


def _python312() -> str | None:
    for name in ("python3.12", "python3.13", "python3.14", "python3"):
        exe = shutil.which(name)
        if not exe or (exe == "/usr/bin/python3" and subprocess.run(["xcode-select", "-p"], capture_output=True).returncode):
            continue
        if subprocess.run([exe, "-c", "import sys; sys.exit(sys.version_info < (3, 12))"], stdin=subprocess.DEVNULL).returncode == 0:
            return exe
    return None


_staged: Path | None = None
_stage_dir: tempfile.TemporaryDirectory | None = None


def staged_app() -> Path:
    """The bundle under test: `AIRSHIP_STAGED_APP`, else one staged once for this process."""
    global _staged, _stage_dir
    if _staged:
        return _staged
    given = os.environ.get("AIRSHIP_STAGED_APP")
    if given:
        _staged = Path(given)
        return _staged
    python = _python312()
    if not shutil.which("swift") or not python:
        raise unittest.SkipTest("set AIRSHIP_STAGED_APP, or install swift and Python 3.12 to stage a bundle")
    _stage_dir = tempfile.TemporaryDirectory(prefix="airship-stage-")
    env = {k: v for k, v in os.environ.items() if not k.startswith("AIRSHIP_") or k in ("AIRSHIP_ARCHS",)}
    env["AIRSHIP_PYTHON"] = python
    env["AIRSHIP_APP_DEST"] = _stage_dir.name
    run = subprocess.run([str(APP / "build.sh"), "--no-open", "--stage", _stage_dir.name], cwd=APP, env=env,
                         stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=1800)
    if run.returncode:
        raise AssertionError(run.stdout + run.stderr)
    _staged = Path(_stage_dir.name) / "Airship.app"
    return _staged


class StagedBundleTests(unittest.TestCase):
    def setUp(self):
        self.app = staged_app()
        self.assertTrue((self.app / "Contents/Info.plist").is_file(), self.app)
        self.plist = plistlib.loads((self.app / "Contents/Info.plist").read_bytes())

    def test_bundled_cli_matches_its_checksums_and_the_app_version(self):
        cli = self.app / "Contents/Resources/cli"
        for name in CLI_FILES:
            self.assertTrue((cli / name).is_file(), name)
        entries = dict(reversed(line.split()) for line in (cli / "SHA256SUMS").read_text().splitlines() if line.strip())
        self.assertEqual(entries.get("airship.pyz"), hashlib.sha256((cli / "airship.pyz").read_bytes()).hexdigest())
        self.assertEqual((cli / "install.sh").read_bytes(), (ROOT / "install.sh").read_bytes())
        self.assertEqual(self.plist["AirshipCLIVersion"], self.plist["CFBundleShortVersionString"])
        python = _python312()
        if python:
            with tempfile.TemporaryDirectory(prefix="airship-home-") as home:
                out = subprocess.run([python, "-I", str(cli / "airship.pyz"), "version", "--json"], stdin=subprocess.DEVNULL,
                                     capture_output=True, text=True, env={**os.environ, "AIRSHIP_HOME": home, "HOME": home}, timeout=60)
            self.assertEqual(out.returncode, 0, out.stderr)
            self.assertEqual(json.loads(out.stdout.splitlines()[-1])["data"]["version"], self.plist["AirshipCLIVersion"])

    def test_info_plist_identity_and_distribution_keys(self):
        self.assertEqual(self.plist["CFBundleIdentifier"], os.environ.get("AIRSHIP_BUNDLE_ID", BUNDLE_ID))
        self.assertEqual(self.plist["CFBundlePackageType"], "APPL")
        self.assertEqual(self.plist["LSMinimumSystemVersion"], "15.0")
        self.assertEqual(self.plist["LSApplicationCategoryType"], "public.app-category.developer-tools")
        self.assertEqual(self.plist["CFBundleSupportedPlatforms"], ["MacOSX"])
        self.assertEqual(self.plist["CFBundleInfoDictionaryVersion"], "6.0")
        self.assertIn("Built by Marker.", self.plist["NSHumanReadableCopyright"])
        self.assertTrue(self.plist["NSHighResolutionCapable"])
        self.assertRegex(self.plist["CFBundleVersion"], r"^[0-9]+(\.[0-9]+)*$")
        self.assertRegex(self.plist["CFBundleShortVersionString"], r"^[0-9][A-Za-z0-9.+-]*$")
        self.assertTrue((self.app / "Contents/MacOS" / self.plist["CFBundleExecutable"]).is_file())

    @unittest.skipUnless(shutil.which("otool"), "Mach-O inspection unavailable")
    def test_packaged_binary_links_the_modern_macos_sdk(self):
        # A legacy SDK silently removes the native sidebar/toolbar branches, even
        # when the resulting app runs on the latest macOS.
        sdk = self.plist.get("DTSDKName", "")
        self.assertRegex(sdk, r"^macosx[0-9]+(?:\.[0-9]+)*$")
        self.assertGreaterEqual(int(sdk.removeprefix("macosx").split(".")[0]), 26)
        binary = self.app / "Contents/MacOS" / self.plist["CFBundleExecutable"]
        load = subprocess.run(["otool", "-l", str(binary)], stdin=subprocess.DEVNULL,
                              capture_output=True, text=True, check=True, timeout=30)
        linked = re.findall(r"^\s+sdk ([0-9]+)(?:\.[0-9]+)*$", load.stdout, re.M)
        self.assertTrue(linked, "the packaged Mach-O must record its SDK")
        self.assertTrue(all(int(major) >= 26 for major in linked), load.stdout)

    def test_only_the_main_executable_is_code(self):
        main = self.app / "Contents/MacOS" / self.plist["CFBundleExecutable"]
        code = [p for p in self.app.rglob("*") if p.is_file() and p != main
                and (p.suffix in (".dylib", ".so") or os.access(p, os.X_OK))]
        self.assertEqual(code, [])

    @unittest.skipUnless(shutil.which("sandbox-exec"), "macOS sandbox unavailable")
    def test_relocated_bundle_loads_resources_and_launches_without_build_tree(self):
        with tempfile.TemporaryDirectory(prefix="airship-relocated-") as work:
            root = Path(work)
            app = root / "Airship.app"
            shutil.copytree(self.app, app, symlinks=True)
            home = root / "home"
            home.mkdir()
            snapshot = root / "preview.png"
            env = {k: v for k, v in os.environ.items() if not k.startswith("AIRSHIP_")}
            env.update(HOME=str(home), CFFIXED_USER_HOME=str(home), AIRSHIP_HOME=str(home / ".airship"),
                       AIRSHIP_TEST_NO_SERVICES="1", AIRSHIP_MOCK="1", AIRSHIP_PREVIEW="1",
                       AIRSHIP_FIXTURES=str(APP / "Fixtures"), AIRSHIP_ICON="paper",
                       AIRSHIP_PREVIEW_SCREEN="settings-appearance", AIRSHIP_SNAPSHOT=str(snapshot))
            # The original package accessor silently fell back to this absolute
            # directory. A relocated bundle must work when that fallback is denied.
            profile = '(version 1)(allow default)(deny file-read* (subpath ' + json.dumps(str(APP / ".build")) + '))'
            command = ["sandbox-exec", "-p", profile,
                       str(app / "Contents/MacOS" / self.plist["CFBundleExecutable"])]
            probe = subprocess.run(command, env={**env, "AIRSHIP_CHECK_RESOURCES": "1"}, cwd=root,
                                   stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30)
            self.assertEqual(probe.returncode, 0, probe.stdout + probe.stderr)
            self.assertEqual(set(probe.stdout.splitlines()), {"icons: ok", "terminal: ok", "terminfo: ok"})
            launch = subprocess.run(command, env=env, cwd=root, stdin=subprocess.DEVNULL,
                                    capture_output=True, text=True, timeout=30)
            self.assertEqual(launch.returncode, 0, launch.stdout + launch.stderr)
            self.assertTrue(snapshot.is_file(), launch.stdout + launch.stderr)

    @unittest.skipUnless(shutil.which("codesign"), "codesign unavailable")
    def test_unsigned_signing_applies_hardened_runtime_and_verifies(self):
        with tempfile.TemporaryDirectory(prefix="airship-sign-") as work:
            copy = Path(work) / "Airship.app"
            shutil.copytree(self.app, copy, symlinks=True)
            sign = subprocess.run([str(APP / "dist/sign.sh"), "--unsigned", str(copy)], stdin=subprocess.DEVNULL,
                                  capture_output=True, text=True, timeout=300)
            self.assertEqual(sign.returncode, 0, sign.stdout + sign.stderr)
            verify = subprocess.run(["codesign", "--verify", "--deep", "--strict", "--verbose=2", str(copy)],
                                    stdin=subprocess.DEVNULL, capture_output=True, text=True)
            self.assertEqual(verify.returncode, 0, verify.stderr)
            details = subprocess.run(["codesign", "-dv", "--verbose=2", str(copy)], capture_output=True, text=True).stderr
            self.assertIn("runtime", next(line for line in details.splitlines() if line.startswith("CodeDirectory")))
            check = subprocess.run([str(APP / "dist/verify.sh"), "--unsigned", str(copy)], stdin=subprocess.DEVNULL,
                                   capture_output=True, text=True, timeout=300)
            self.assertEqual(check.returncode, 0, check.stdout + check.stderr)


@unittest.skipUnless(shutil.which("swiftc"), "Swift toolchain unavailable")
class CLIInstallHarnessTests(unittest.TestCase):
    """The app's installer logic without XCTest; with a staged bundle it also runs the real install.sh."""

    def test_swift_cli_install_regressions(self):
        with tempfile.TemporaryDirectory(prefix="airship-swift-") as directory:
            binary = Path(directory) / "cli-install-tests"
            sources = [APP / "Sources" / "Airship" / f"{name}.swift" for name in ("Model", "CLI", "Feed", "CLIInstall")]
            sources.append(activity_labels(directory))
            build = subprocess.run(
                [shutil.which("swiftc"), "-swift-version", "5", *map(str, sources),
                 str(APP / "Tests" / "CLIInstallHarness.swift"), "-o", str(binary)],
                stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=120)
            self.assertEqual(build.returncode, 0, build.stdout + build.stderr)
            env = {k: v for k, v in os.environ.items() if k not in ("AIRSHIP_HOME", "AIRSHIP_BUNDLE_ID", "AIRSHIP_CLI")}
            env["HOME"] = directory
            python = _python312()
            try:
                staged = staged_app()
            except unittest.SkipTest:
                staged = None
            if staged and python:
                env["AIRSHIP_STAGED_APP"] = str(staged)
                env["AIRSHIP_TEST_PYTHON"] = python
            run = subprocess.run([str(binary)], stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=120, env=env)
            self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
            self.assertIn("CLIInstall regressions passed", run.stdout)
            if staged and python:
                self.assertIn("real installer: Installed", run.stdout)


class HomebrewRenderTests(unittest.TestCase):
    def test_renders_formula_and_cask_from_checksums(self):
        with tempfile.TemporaryDirectory(prefix="airship-brew-") as work:
            pyz = Path(work) / "airship.pyz"
            dmg = Path(work) / "Airship-1.2.3.dmg"
            pyz.write_bytes(b"pyz")
            dmg.write_bytes(b"dmg")
            self.assertEqual(render.main(["--version", "1.2.3", "--repo", "example/airship", "--pyz", str(pyz), "--dmg", str(dmg), "--out", work]), 0)
            formula = (Path(work) / "agentairship.rb").read_text()
            cask = (Path(work) / "airship.rb").read_text()
        self.assertIn(f'sha256 "{hashlib.sha256(b"pyz").hexdigest()}"', formula)
        self.assertIn('url "https://github.com/example/airship/releases/download/v1.2.3/airship.pyz"', formula)
        self.assertIn('homepage "https://airship.party"', formula)
        self.assertIn('cask "airship"', cask)
        self.assertIn('version "1.2.3"', cask)
        self.assertIn(f'sha256 "{hashlib.sha256(b"dmg").hexdigest()}"', cask)
        self.assertIn('url "https://github.com/example/airship/releases/download/v#{version}/Airship-#{version}.dmg"', cask)
        self.assertIn(f"{BUNDLE_ID}.tmux.plist", cask)
        for rendered in (formula, cask):
            self.assertNotRegex(rendered, r"@[A-Z_]+@")

    def test_rejects_bad_versions_and_dmg_names(self):
        with self.assertRaises(ValueError):
            render.values("v1.0", "example/airship", None, None)
        with self.assertRaises(ValueError):
            render.values("1.0.0", "https://github.com/example/airship", None, None)
        with self.assertRaises(ValueError):
            render.render("x @NOPE@", {})
        with tempfile.TemporaryDirectory(prefix="airship-brew-") as work:
            dmg = Path(work) / "Airship-unsigned.dmg"
            dmg.write_bytes(b"x")
            with self.assertRaises(SystemExit):
                render.main(["--version", "1.0.0", "--repo", "example/airship", "--dmg", str(dmg), "--out", work])


if __name__ == "__main__":
    unittest.main()
