"""Scrub tests (docs/spec/testing.md §7).

- the working tree (tracked + untracked-but-not-ignored files) is clean;
- when commits exist, every commit's author/committer identity and message are clean;
- the scanner itself detects each kind of leak (hashed tokens, bigrams, context aliases,
  legacy prefixes, patterns, binary metadata, archives, retired binaries, junk paths).
"""

from __future__ import annotations

import tests  # Bootstrap before airship imports.

import hashlib
import io
import os
import struct
import subprocess
import sys
import tempfile
import unittest
import zipfile
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from tests.scrub import scan  # noqa: E402

SALT = "airship-scrub-v1:"
# Test-only tokens: nonsense words, never real data.
TOKEN, BIGRAM, ALIAS, PREFIX = "zorblax", "quix vandle", "boxmoxy", "oldtool"
# Pattern samples are assembled at runtime so this file itself stays clean.
HOME_SAMPLE = "/Us" + "ers/somebody"
MODEL_SAMPLE = "GP" + "T-9-turbo"


def _h(t: str) -> str:
    return hashlib.sha256((SALT + t).encode()).hexdigest()


def _rules(**kw) -> scan.Rules:
    import re
    entries = [
        {"sha256": _h(TOKEN), "kind": "person", "match": "token", "scope": "all"},
        {"sha256": _h(BIGRAM), "kind": "private_product", "match": "bigram", "scope": "all"},
        {"sha256": _h(ALIAS), "kind": "host_alias", "match": "context", "scope": "all"},
        {"sha256": _h(PREFIX), "kind": "codename", "match": "prefix", "scope": "shipped"},
    ]
    pats = [{"id": "home_path", "kind": "path", "regex": r"/Users/(?!(?:you|alice|bob)\b)[A-Za-z0-9._-]+",
             "flags": "", "exempt": []},
            {"id": "model_slug", "kind": "model_id", "regex": r"\bgpt-[0-9][a-z0-9.-]*", "flags": "i",
             "exempt": ["tests/fixtures/**"]},
            {"id": "aws_key_id", "kind": "secret", "regex": r"\bAKIA[0-9A-Z]{16}\b", "flags": "",
             "exempt": []}]
    for p in pats:
        p["_re"] = re.compile(p["regex"], re.I if "i" in p["flags"] else 0)
    allow = kw.get("allow", [])
    retired = kw.get("retired", set())
    return scan.Rules.build(SALT, entries, pats, allow, retired,
                            {"name": "Some One", "email": "1+someone@users.noreply.github.com"})


def _png_with_text(key: str, value: str, kind: bytes = b"tEXt") -> bytes:
    def chunk(t: bytes, body: bytes) -> bytes:
        return struct.pack(">I", len(body)) + t + body + struct.pack(">I", zlib.crc32(t + body))
    if kind == b"zTXt":
        body = key.encode() + b"\0\0" + zlib.compress(value.encode())
    else:
        body = key.encode() + b"\0" + value.encode()
    ihdr = struct.pack(">IIBBBBB", 1, 1, 8, 0, 0, 0, 0)
    return scan.PNG_SIG + chunk(b"IHDR", ihdr) + chunk(kind, body) + chunk(b"IEND", b"")


class TestWorkingTree(unittest.TestCase):
    def test_tree_is_clean(self):
        hits = scan.scan_tree(scan.Rules.load(), ROOT)
        self.assertEqual([h.render() for h in hits], [])

    def test_history_is_clean(self):
        if not scan.has_commits(ROOT):
            self.skipTest("no commits yet")
        rules = scan.Rules.load()
        hits = scan.scan_commits(rules, ["--all"], ROOT) + scan.scan_refs(rules, ROOT)
        self.assertEqual([h.render() for h in hits], [])


class TestScanner(unittest.TestCase):
    def setUp(self):
        self.r = _rules()

    def kinds(self, path, text):
        return sorted({(h.check, h.kind) for h in scan.scan_text(self.r, path, text)})

    def test_hashed_word_and_slug(self):
        self.assertIn(("denylist", "person"), self.kinds("a.md", f"hello {TOKEN.title()}!"))
        self.assertIn(("denylist", "person"), self.kinds("a.md", f"see ~/x/{TOKEN}/work"))
        self.assertEqual(self.kinds("a.md", "hello world"), [])

    def test_hits_never_echo_the_token(self):
        for h in scan.scan_text(self.r, "a.md", f"{TOKEN} here"):
            self.assertNotIn(TOKEN, h.render())

    def test_bigram(self):
        self.assertIn(("denylist-bigram", "private_product"), self.kinds("a.md", "Quix  Vandle docs"))
        self.assertEqual(self.kinds("a.md", "quix alone, vandle alone"), [])

    def test_context_alias(self):
        self.assertIn(("denylist-context", "host_alias"), self.kinds("a.sh", f"ssh {ALIAS} uptime"))
        self.assertIn(("denylist-context", "host_alias"), self.kinds("a.sh", f"x --host {ALIAS}"))
        self.assertIn(("denylist-context", "host_alias"), self.kinds("a.json", f'"host": "{ALIAS}"'))
        self.assertEqual(self.kinds("a.md", f"a {ALIAS} in prose"), [])

    def test_legacy_prefix_only_in_shipped_paths(self):
        self.assertIn(("legacy-name", "codename"), self.kinds("airship/x.py", f"run {PREFIX}-status"))
        self.assertIn(("legacy-name", "codename"), self.kinds("README.md", f"~/.{PREFIX}"))
        self.assertIn(("legacy-name", "codename"), self.kinds("airship/x.py", f"{PREFIX.upper()}_HOME"))
        self.assertEqual(self.kinds("docs/spec/porting-map.md", f"{PREFIX}-status"), [])
        self.assertEqual(self.kinds("airship/x.py", f"an {PREFIX} word"), [])

    def test_patterns_and_exemptions(self):
        self.assertIn(("home_path", "path"), self.kinds("a.md", HOME_SAMPLE + "/src"))
        self.assertEqual(self.kinds("a.md", "/Users/you/src"), [])
        self.assertIn(("model_slug", "model_id"), self.kinds("a.md", "use " + MODEL_SAMPLE))
        self.assertEqual(self.kinds("tests/fixtures/roster.json", MODEL_SAMPLE.lower()), [])

    def test_secret_excerpt_is_hidden(self):
        hits = scan.scan_text(self.r, "a.env", "key=AKIA" + "A" * 16)
        self.assertEqual([(h.check, h.text) for h in hits], [("aws_key_id", "")])

    def test_allowlist_is_one_exact_line(self):
        r = _rules(allow=[{"path": "README.md", "line": f"by {TOKEN}", "reason": "t"}])
        self.assertEqual(scan.scan_text(r, "README.md", f"by {TOKEN}\n"), [])
        self.assertTrue(scan.scan_text(r, "README.md", f"by {TOKEN} too\n"))
        self.assertTrue(scan.scan_text(r, "other.md", f"by {TOKEN}\n"))

    def test_png_text_chunks(self):
        for kind in (b"tEXt", b"zTXt"):
            data = _png_with_text("Author", TOKEN, kind)
            hits = scan.scan_blob(self.r, "app/icon.png", data)
            self.assertTrue(any(h.kind == "person" for h in hits), kind)

    def test_png_embedded_in_container(self):
        data = b"icns\0\0\0\0" + _png_with_text("Comment", TOKEN)
        hits = scan.scan_blob(self.r, "app/Icon.icns", data)
        self.assertTrue(any("png0" in h.path for h in hits))

    def test_binary_printable_runs(self):
        data = b"\0\x01\x02" + (HOME_SAMPLE + "/x").encode() + b"\0\xff"
        hits = scan.scan_blob(self.r, "lib.bin", data)
        self.assertTrue(any(h.check == "home_path" for h in hits))

    def test_compressed_image_bytes_are_not_scanned_as_text(self):
        # Accidental printable runs in pixel data must not fail a regenerated icon.
        noise = (TOKEN + " " + HOME_SAMPLE).encode()
        for suffix in ("png", "icns", "ico", "jpg", "webp"):
            with self.subTest(suffix=suffix):
                self.assertEqual(scan.scan_blob(self.r, "app/icon." + suffix, b"\0" + noise), [])
        # Structured metadata remains subject to every rule, even in a container.
        image = b"icns\0" + _png_with_text("Comment", HOME_SAMPLE)
        self.assertTrue(any(h.check == "home_path" for h in scan.scan_blob(self.r, "app/icon.icns", image)))

    def test_zip_members(self):
        buf = io.BytesIO()
        with zipfile.ZipFile(buf, "w") as zf:
            zf.writestr("airship/__init__.py", f"# {TOKEN}\n")
        hits = scan.scan_blob(self.r, "dist/airship.pyz", buf.getvalue())
        self.assertTrue(any("!airship/__init__.py" in h.path for h in hits))

    def test_plist(self):
        import plistlib
        data = plistlib.dumps({"CFBundleIdentifier": f"x.{TOKEN}.app"}, fmt=plistlib.FMT_BINARY)
        hits = scan.scan_blob(self.r, "app/Info.plist", data)
        self.assertTrue(any(h.kind == "person" for h in hits))

    def test_retired_binary(self):
        blob = b"\x89old-icon\0bytes"
        r = _rules(retired={hashlib.sha256(blob).hexdigest()})
        hits = scan.scan_blob(r, "app/icon.png", blob)
        self.assertIn("retired-binary", [h.check for h in hits])

    def test_junk_paths(self):
        hits = scan.junk_hits(["airship/__pycache__/x.pyc", "dist/airship.pyz", "app/.build/a",
                               "a/.DS_Store", "airship/x.py"])
        self.assertEqual(len(hits), 4)

    def test_identity(self):
        good = ("Some One", "1+someone@users.noreply.github.com")
        rows = [("a" * 40, *good, *good), ("b" * 40, "Other", "x@example.com", *good)]
        hits = scan.identity_hits(self.r, rows)
        self.assertEqual([(h.path, h.check) for h in hits], [("commit bbbbbbbbbbbb", "author-identity")])

    def test_commit_identity_and_message_via_git(self):
        with tempfile.TemporaryDirectory() as d:
            repo = Path(d)
            env = {**os.environ, "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1"}

            def g(*args, **extra):
                e = {**env, **extra}
                subprocess.run(["git", *args], cwd=repo, check=True, capture_output=True,
                               stdin=subprocess.DEVNULL, env=e)

            g("init", "-q")
            (repo / "f.txt").write_text("ok\n")
            g("add", "f.txt")
            g("commit", "-q", "-m", f"mention {TOKEN}",
              GIT_AUTHOR_NAME="Other", GIT_AUTHOR_EMAIL="x@example.com",
              GIT_COMMITTER_NAME="Some One", GIT_COMMITTER_EMAIL="1+someone@users.noreply.github.com")
            hits = scan.scan_commits(self.r, ["--all"], repo, trees=True)
            checks = sorted({h.check for h in hits})
            self.assertEqual(checks, ["author-identity", "denylist"])

    def test_real_rules_load(self):
        r = scan.Rules.load()
        self.assertTrue(r.hashes.get("token"))
        self.assertTrue(r.patterns)
        self.assertEqual(set(r.identity), {"note", "name", "email"})


if __name__ == "__main__":
    unittest.main()
