#!/usr/bin/env python3
"""Scrub scanner (docs/spec/testing.md §7): nothing ties the repo to a private operator, their
machines, a private product or a concrete model.

    scan.py --tree                  tracked + untracked-but-not-ignored files
    scan.py --history [--all-objects]  every commit's identity and message, refs, (every blob)
    scan.py --commits A..B          each commit in the range: tree, message, identity
    scan.py --staged                staged blobs
    scan.py --message FILE [--identity]   a commit message (+ the configured identity)
    scan.py --paths P [P…]          files or directories (release artifacts)

Hashed denylist hits are reported by kind only; the token itself is never printed.
Exit 0 when clean, 1 on hits, 2 on usage errors.
"""

from __future__ import annotations

import argparse
import fnmatch
import hashlib
import io
import json
import os
import plistlib
import re
import struct
import subprocess
import sys
import zipfile
import zlib
from dataclasses import dataclass, field
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent

# Files whose content is scrub configuration, not product.
EXEMPT = {"tests/scrub/denylist.json", "tests/scrub/patterns.json", "tests/scrub/identity.json",
          "tests/scrub/binaries.json", "tests/scrub/allow.json"}
SHIPPED_PREFIXES = ("airship/", "app/", "integrations/", "packaging/", "docs/")
SHIPPED_FILES = ("install.sh", "README.md")
JUNK = (re.compile(r"(^|/)__pycache__/"), re.compile(r"(^|/)\.ruff_cache/"),
        re.compile(r"^app/\.build/"), re.compile(r"^dist/"), re.compile(r"(^|/)\.DS_Store$"),
        re.compile(r"\.pyc$"))
BINARY_EXT = {".png", ".icns", ".ico", ".jpg", ".jpeg", ".gif", ".pdf", ".pyz", ".zip",
              ".plist", ".car", ".nib", ".dylib", ".so", ".a", ".o", ".woff", ".woff2", ".ttf"}
# Compressed image pixels are not text. Keep scanning structured PNG metadata,
# including embedded PNGs in ICNS, without interpreting random pixel bytes as prose.
IMAGE_EXT = {".png", ".icns", ".ico", ".jpg", ".jpeg", ".gif", ".webp", ".avif", ".heic"}

WORD = re.compile(r"[a-z0-9]+")
SLUG = re.compile(r"[a-z0-9][a-z0-9._/-]*")
PREFIX = re.compile(r"(?:^|[^a-z0-9])([.@]?)([a-z0-9]+)([-_/]?)")
CONTEXT = re.compile(r"(?:\bssh\s+(?:-\S+\s+)*|--host[ =]|\"host\"\s*:\s*\"|^\s*Host\s+|\b[a-z0-9._-]+@)"
                     r"([A-Za-z0-9._-]+)", re.M)


@dataclass
class Hit:
    path: str
    line: int
    kind: str
    check: str
    text: str = ""          # never the denylisted token; a short excerpt for pattern hits

    def render(self) -> str:
        loc = f"{self.path}:{self.line}" if self.line else self.path
        extra = f"  {self.text}" if self.text else ""
        return f"{loc}: {self.check} ({self.kind}){extra}"


@dataclass
class Rules:
    salt: str
    entries: dict[str, list[dict]]                    # match mode -> entries
    hashes: dict[str, dict[str, dict]]                 # match mode -> sha -> entry
    patterns: list[dict]
    allow: list[dict]
    retired: set[str]
    identity: dict
    extra_plain: set[str] = field(default_factory=set)

    @classmethod
    def load(cls, root: Path = HERE) -> "Rules":
        deny = json.loads((root / "denylist.json").read_text())
        pats = json.loads((root / "patterns.json").read_text())["patterns"]
        for p in pats:
            p["_re"] = re.compile(p["regex"], re.I if "i" in p.get("flags", "") else 0)
        allow = json.loads((root / "allow.json").read_text())["allow"]
        retired = set(json.loads((root / "binaries.json").read_text())["retired"])
        identity = json.loads((root / "identity.json").read_text())
        return cls.build(deny["salt"], deny["entries"], pats, allow, retired, identity)

    @classmethod
    def build(cls, salt: str, entries: list[dict], patterns: list[dict], allow: list[dict],
              retired: set[str], identity: dict) -> "Rules":
        by_mode: dict[str, list[dict]] = {}
        hashes: dict[str, dict[str, dict]] = {}
        for e in entries:
            by_mode.setdefault(e["match"], []).append(e)
            hashes.setdefault(e["match"], {})[e["sha256"]] = e
        r = cls(salt, by_mode, hashes, patterns, allow, retired, identity)
        extra = os.environ.get("AIRSHIP_SCRUB_EXTRA")
        if extra and Path(extra).is_file():
            r.extra_plain = {ln.strip().lower() for ln in Path(extra).read_text().splitlines()
                             if ln.strip() and not ln.startswith("#")}
        return r

    def h(self, token: str) -> str:
        return hashlib.sha256((self.salt + token.lower()).encode()).hexdigest()


def is_shipped(path: str) -> bool:
    if path.startswith("docs/spec/"):
        return False
    return path.startswith(SHIPPED_PREFIXES) or path in SHIPPED_FILES


def _allowed(rules: Rules, path: str, line: str) -> bool:
    return any(a["path"] == path and a["line"] == line.strip() for a in rules.allow)


def _scope_ok(entry: dict, path: str) -> bool:
    return entry.get("scope", "all") == "all" or is_shipped(path)


def scan_text(rules: Rules, path: str, text: str, *, patterns: bool = True,
              tokens: bool = True) -> list[Hit]:
    """Every hashed-token and pattern hit in one text."""
    hits: list[Hit] = []
    if path in EXEMPT:
        return hits
    tok_h = rules.hashes.get("token", {})
    big_h = rules.hashes.get("bigram", {})
    ctx_h = rules.hashes.get("context", {})
    pre_h = rules.hashes.get("prefix", {})
    for n, raw in enumerate(text.splitlines(), 1):
        if _allowed(rules, path, raw):
            continue
        low = raw.lower()
        if tokens:
            words = WORD.findall(low)
            cands = set(words) | {s.rstrip("./-") for s in SLUG.findall(low)}
            for c in cands:
                e = tok_h.get(rules.h(c))
                if e and _scope_ok(e, path):
                    hits.append(Hit(path, n, e["kind"], "denylist"))
                if c in rules.extra_plain:
                    hits.append(Hit(path, n, "extra", "denylist"))
            for a, b in zip(words, words[1:]):
                e = big_h.get(rules.h(f"{a} {b}"))
                if e and _scope_ok(e, path):
                    hits.append(Hit(path, n, e["kind"], "denylist-bigram"))
                if f"{a} {b}" in rules.extra_plain:
                    hits.append(Hit(path, n, "extra", "denylist-bigram"))
            for m in CONTEXT.finditer(raw):
                e = ctx_h.get(rules.h(m.group(1).lower()))
                if e and _scope_ok(e, path):
                    hits.append(Hit(path, n, e["kind"], "denylist-context"))
            if pre_h:
                for m in PREFIX.finditer(low):
                    if not (m.group(1) or m.group(3)):
                        continue
                    e = pre_h.get(rules.h(m.group(2)))
                    if e and _scope_ok(e, path):
                        hits.append(Hit(path, n, e["kind"], "legacy-name"))
        if patterns:
            for p in rules.patterns:
                if any(fnmatch.fnmatch(path, g) for g in p.get("exempt", [])):
                    continue
                m = p["_re"].search(raw)
                if m:
                    excerpt = "" if p["kind"] == "secret" else m.group(0)[:60]
                    hits.append(Hit(path, n, p["kind"], p["id"], excerpt))
    # one report per (line, check, kind)
    seen, out = set(), []
    for h in hits:
        k = (h.path, h.line, h.check, h.kind)
        if k not in seen:
            seen.add(k)
            out.append(h)
    return out


# --- binaries ---------------------------------------------------------------------------------

PNG_SIG = b"\x89PNG\r\n\x1a\n"


def png_text(data: bytes) -> list[str]:
    """Text from a PNG's tEXt, zTXt and iTXt chunks."""
    out: list[str] = []
    if not data.startswith(PNG_SIG):
        return out
    i = len(PNG_SIG)
    while i + 8 <= len(data):
        length, ctype = struct.unpack(">I4s", data[i:i + 8])
        body = data[i + 8:i + 8 + length]
        i += 12 + length
        try:
            if ctype == b"tEXt":
                k, _, v = body.partition(b"\0")
                out.append(f"{k.decode('latin-1')}: {v.decode('latin-1')}")
            elif ctype == b"zTXt":
                k, _, rest = body.partition(b"\0")
                out.append(f"{k.decode('latin-1')}: {zlib.decompress(rest[1:]).decode('latin-1')}")
            elif ctype == b"iTXt":
                k, _, rest = body.partition(b"\0")
                comp, rest = rest[0], rest[2:]
                _lang, _, rest = rest.partition(b"\0")
                _trans, _, txt = rest.partition(b"\0")
                if comp:
                    txt = zlib.decompress(txt)
                out.append(f"{k.decode('latin-1')}: {txt.decode('utf-8', 'replace')}")
        except (zlib.error, IndexError, UnicodeDecodeError):
            continue
        if ctype == b"IEND":
            break
    return out


def embedded_pngs(data: bytes) -> list[bytes]:
    """PNG images embedded in a container (ICNS and the like)."""
    out, start = [], 0
    while True:
        j = data.find(PNG_SIG, start)
        if j < 0:
            return out
        k = data.find(b"IEND", j)
        end = k + 8 if k >= 0 else len(data)
        out.append(data[j:end])
        start = end


def printable_runs(data: bytes, min_len: int = 4) -> list[str]:
    return [m.group(0).decode("ascii") for m in re.finditer(rb"[\x20-\x7e]{%d,}" % min_len, data)]


def is_binary(path: str, data: bytes) -> bool:
    return Path(path).suffix.lower() in BINARY_EXT | IMAGE_EXT or b"\0" in data[:8192]


def binary_texts(path: str, data: bytes) -> list[tuple[str, str]]:
    """(label, text) pairs to scan for a binary file."""
    out: list[tuple[str, str]] = []
    suffix = Path(path).suffix.lower()
    if data.startswith(PNG_SIG):
        out.append((f"{path}[png-text]", "\n".join(png_text(data))))
    for k, png in enumerate(embedded_pngs(data) if not data.startswith(PNG_SIG) else []):
        out.append((f"{path}[png{k}-text]", "\n".join(png_text(png))))
    if suffix == ".plist" or data.startswith(b"bplist"):
        try:
            out.append((f"{path}[plist]", json.dumps(plistlib.loads(data), default=str, indent=1)))
        except Exception:
            pass
    if zipfile.is_zipfile(io.BytesIO(data)):
        try:
            with zipfile.ZipFile(io.BytesIO(data)) as zf:
                for info in zf.infolist():
                    member = zf.read(info)
                    label = f"{path}!{info.filename}"
                    out.append((label + "[name]", info.filename))
                    if is_binary(info.filename, member):
                        out += binary_texts(label, member)
                    else:
                        out.append((label, member.decode("utf-8", "replace")))
        except zipfile.BadZipFile:
            pass
    if suffix not in IMAGE_EXT and not data.startswith(PNG_SIG):
        out.append((f"{path}[strings]", "\n".join(printable_runs(data))))
    return out


def scan_blob(rules: Rules, path: str, data: bytes) -> list[Hit]:
    hits: list[Hit] = []
    if path in EXEMPT:
        return hits
    if hashlib.sha256(data).hexdigest() in rules.retired:
        hits.append(Hit(path, 0, "retired_binary", "retired-binary"))
    if is_binary(path, data):
        for label, text in binary_texts(path, data):
            for h in scan_text(rules, path, text):
                h.path = label
                hits.append(h)
        return hits
    return hits + scan_text(rules, path, data.decode("utf-8", "replace"))


def junk_hits(paths: list[str]) -> list[Hit]:
    return [Hit(p, 0, "junk", "junk-path") for p in paths if any(j.search(p) for j in JUNK)]


# --- git ----------------------------------------------------------------------------------------


def git(*args: str, cwd: Path = REPO, input: bytes | None = None) -> subprocess.CompletedProcess:
    return subprocess.run(["git", *args], cwd=cwd, capture_output=True, input=input,
                          stdin=None if input is not None else subprocess.DEVNULL,
                          env={**os.environ, "GIT_TERMINAL_PROMPT": "0"})


def has_commits(cwd: Path = REPO) -> bool:
    return git("rev-parse", "--verify", "-q", "HEAD", cwd=cwd).returncode == 0


def tree_files(cwd: Path = REPO) -> list[str]:
    """Tracked files plus untracked files that are not ignored."""
    cp = git("ls-files", "-z", "--cached", "--others", "--exclude-standard", cwd=cwd)
    if cp.returncode != 0:
        raise RuntimeError(cp.stderr.decode(errors="replace"))
    return sorted({p for p in cp.stdout.decode().split("\0") if p})


def scan_tree(rules: Rules, cwd: Path = REPO, extra_paths: list[str] = ()) -> list[Hit]:
    files = tree_files(cwd)
    hits = junk_hits(files)
    for rel in list(files) + [p for p in extra_paths if p not in files]:
        full = cwd / rel
        if not full.is_file() or full.is_symlink():
            continue
        hits += scan_blob(rules, rel, full.read_bytes())
    return hits


def identity_hits(rules: Rules, rows: list[tuple[str, str, str, str, str]]) -> list[Hit]:
    want = (rules.identity["name"], rules.identity["email"])
    out = []
    for sha, an, ae, cn, ce in rows:
        if (an, ae) != want:
            out.append(Hit(f"commit {sha[:12]}", 0, "identity", "author-identity"))
        if (cn, ce) != want:
            out.append(Hit(f"commit {sha[:12]}", 0, "identity", "committer-identity"))
    return out


def commit_rows(rev_args: list[str], cwd: Path = REPO) -> list[dict]:
    fmt = "%H%x00%an%x00%ae%x00%cn%x00%ce%x00%B%x1e"
    cp = git("log", f"--format={fmt}", *rev_args, cwd=cwd)
    if cp.returncode != 0:
        return []
    rows = []
    for rec in cp.stdout.decode("utf-8", "replace").split("\x1e"):
        rec = rec.strip("\n")
        if not rec:
            continue
        parts = rec.split("\0", 5)
        if len(parts) == 6:
            rows.append(dict(zip(("sha", "an", "ae", "cn", "ce", "msg"), parts)))
    return rows


def scan_commits(rules: Rules, rev_args: list[str], cwd: Path = REPO, *,
                 trees: bool = False) -> list[Hit]:
    rows = commit_rows(rev_args, cwd)
    hits = identity_hits(rules, [(r["sha"], r["an"], r["ae"], r["cn"], r["ce"]) for r in rows])
    for r in rows:
        hits += scan_text(rules, f"commit {r['sha'][:12]} message", r["msg"])
        if trees:
            ls = git("ls-tree", "-r", "-z", r["sha"], cwd=cwd).stdout.decode().split("\0")
            paths = []
            for entry in ls:
                if not entry:
                    continue
                meta, _, path = entry.partition("\t")
                paths.append(path)
                if meta.split()[1] == "blob":
                    data = git("cat-file", "blob", meta.split()[2], cwd=cwd).stdout
                    hits += scan_blob(rules, path, data)
            hits += junk_hits(paths)
    return hits


def scan_refs(rules: Rules, cwd: Path = REPO) -> list[Hit]:
    cp = git("for-each-ref", "--format=%(refname)", cwd=cwd)
    hits = []
    for ref in cp.stdout.decode().splitlines():
        hits += [Hit(f"ref {ref}", 0, h.kind, h.check) for h in scan_text(rules, "ref", ref)]
    return hits


def scan_all_objects(rules: Rules, cwd: Path = REPO) -> list[Hit]:
    cp = git("rev-list", "--all", "--objects", cwd=cwd)
    hits = []
    for line in cp.stdout.decode().splitlines():
        sha, _, path = line.partition(" ")
        if git("cat-file", "-t", sha, cwd=cwd).stdout.strip() != b"blob":
            continue
        data = git("cat-file", "blob", sha, cwd=cwd).stdout
        hits += scan_blob(rules, path or sha, data)
    return hits


def scan_staged(rules: Rules, cwd: Path = REPO) -> list[Hit]:
    cp = git("diff", "--cached", "--name-only", "-z", "--diff-filter=ACMR", cwd=cwd)
    paths = [p for p in cp.stdout.decode().split("\0") if p]
    hits = junk_hits(paths)
    for p in paths:
        hits += scan_blob(rules, p, git("show", f":{p}", cwd=cwd).stdout)
    return hits


def configured_identity(cwd: Path = REPO) -> list[Hit]:
    rules = Rules.load()
    rows = []
    for var in ("GIT_AUTHOR_IDENT", "GIT_COMMITTER_IDENT"):
        ident = git("var", var, cwd=cwd).stdout.decode().strip()
        m = re.match(r"^(.*) <([^>]*)>", ident)
        if m:
            rows.append((var, m.group(1), m.group(2), m.group(1), m.group(2)))
    return identity_hits(rules, rows)


def scan_paths(rules: Rules, targets: list[str]) -> list[Hit]:
    hits = []
    for t in targets:
        p = Path(t)
        files = [p] if p.is_file() else sorted(x for x in p.rglob("*") if x.is_file())
        for f in files:
            hits += scan_blob(rules, str(f), f.read_bytes())
    return hits


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--tree", action="store_true")
    ap.add_argument("--history", action="store_true")
    ap.add_argument("--all-objects", action="store_true")
    ap.add_argument("--commits", metavar="RANGE")
    ap.add_argument("--staged", action="store_true")
    ap.add_argument("--message", metavar="FILE")
    ap.add_argument("--identity", action="store_true")
    ap.add_argument("--paths", nargs="+")
    ap.add_argument("--json", action="store_true")
    a = ap.parse_args(argv)
    rules = Rules.load()
    hits: list[Hit] = []
    if a.tree:
        hits += scan_tree(rules)
    if a.history and has_commits():
        hits += scan_commits(rules, ["--all"])
        hits += scan_refs(rules)
        if a.all_objects:
            hits += scan_all_objects(rules)
    if a.commits:
        hits += scan_commits(rules, [a.commits], trees=True)
    if a.staged:
        hits += scan_staged(rules)
    if a.message:
        hits += scan_text(rules, "commit message", Path(a.message).read_text())
    if a.identity:
        hits += configured_identity()
    if a.paths:
        hits += scan_paths(rules, a.paths)
    if not any((a.tree, a.history, a.commits, a.staged, a.message, a.identity, a.paths)):
        ap.error("nothing to scan (try --tree)")
    if a.json:
        print(json.dumps([h.__dict__ for h in hits], indent=1))
    else:
        for h in hits:
            print(h.render())
        print(f"scrub: {len(hits)} hit(s)", file=sys.stderr)
    return 1 if hits else 0


if __name__ == "__main__":
    sys.exit(main())
