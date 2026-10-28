"""README translations preserve navigation, local assets and executable examples."""
from __future__ import annotations

import hashlib
from html.parser import HTMLParser
from pathlib import Path
import re
import sys
import unittest
from urllib.parse import unquote, urlsplit

ROOT = Path(__file__).resolve().parents[1]
LANGUAGES = {
    "en": "English", "zh-CN": "简体中文", "zh-TW": "繁體中文", "ja": "日本語",
    "ko": "한국어", "es": "Español", "pt-BR": "Português", "de": "Deutsch",
    "fr": "Français", "ru": "Русский", "vi": "Tiếng Việt", "tr": "Türkçe",
}
BASE = "https://github.com/marker-ai/airship/blob/main/"
SOURCE = re.compile(r"^<!-- Translated from README.md; source-blob: ([0-9a-f]{40}) -->$", re.M)


def readmes() -> dict[str, Path]:
    return {code: ROOT / ("README.md" if code == "en" else f"docs/i18n/README.{code}.md")
            for code in LANGUAGES}


def blob_hash(data: bytes) -> str:
    return hashlib.sha1(b"blob " + str(len(data)).encode() + b"\0" + data).hexdigest()


def fenced_blocks(data: bytes) -> list[bytes]:
    """Include opening/closing fences and line endings in byte comparisons."""
    blocks = []
    current = None
    fence = b""
    for line in data.splitlines(keepends=True):
        if current is None:
            match = re.match(rb" {0,3}(`{3,}|~{3,})", line)
            if match:
                fence = match[1]
                current = [line]
        else:
            current.append(line)
            if re.fullmatch(rb" {0,3}" + re.escape(fence[:1]) + rb"{" +
                            str(len(fence)).encode() + rb",}[ \t]*(?:\r?\n)?", line):
                blocks.append(b"".join(current))
                current = None
    if current is not None:
        raise ValueError("unclosed Markdown fence")
    return blocks


class AssetLinks(HTMLParser):
    def __init__(self):
        super().__init__()
        self.links = []

    def handle_starttag(self, tag, attrs):
        for name, value in attrs:
            if value and name in {"href", "src"}:
                self.links.append(value)
            elif value and name == "srcset":
                self.links.extend(item.strip().split()[0] for item in value.split(","))


def link_targets(text: str) -> list[str]:
    # Code examples may contain paths and Markdown-looking strings, not links.
    for block in fenced_blocks(text.encode()):
        text = text.replace(block.decode(), "")
    text = re.sub(r"`+[^`\n]*`+", "", text)
    parser = AssetLinks()
    parser.feed(text)
    targets = parser.links
    # README inline links/images and reference definitions, including angle destinations.
    targets += [m[0] or m[1] for m in re.findall(
        r"\]\(\s*(?:<([^>]+)>|([^\s)]+))(?:\s+\"[^\"]*\")?\s*\)", text)]
    targets += [m[0] or m[1] for m in re.findall(
        r"^ {0,3}\[[^\]]+\]:\s*(?:<([^>]+)>|(\S+))", text, re.M)]
    return targets


def missing_local_links(path: Path) -> list[str]:
    missing = []
    for target in link_targets(path.read_text(encoding="utf-8")):
        url = urlsplit(target)
        if url.scheme or url.netloc:
            continue
        destination = ((ROOT if url.path.startswith("/") else path.parent) /
                       unquote(url.path.lstrip("/"))) if url.path else path
        if not destination.exists():
            missing.append(target)
        elif url.fragment and destination.suffix == ".md":
            if unquote(url.fragment) not in markdown_anchors(destination.read_text(encoding="utf-8")):
                missing.append(target)
    return missing


def markdown_anchors(text: str) -> set[str]:
    """GitHub-style heading anchors, including duplicate headings and explicit IDs."""
    anchors = set(re.findall(r'(?:id|name)=[\"\']([^\"\']+)[\"\']', text))
    counts = {}
    for heading in re.findall(r"^ {0,3}#{1,6}\s+(.+?)(?:\s+#+)?$", text, re.M):
        heading = re.sub(r"<[^>]+>", "", heading).lower()
        heading = re.sub(r"\[([^\]]+)\]\([^)]+\)", r"\1", heading)
        slug = re.sub(r"[^\w\- ]", "", heading).replace(" ", "-")
        count = counts.get(slug, 0)
        counts[slug] = count + 1
        anchors.add(f"{slug}-{count}" if count else slug)
    return anchors


class ReadmeI18nTests(unittest.TestCase):
    def test_languages_and_switchers(self):
        paths = readmes()
        self.assertEqual({p.name for p in (ROOT / "docs/i18n").glob("README.*.md")},
                         {p.name for code, p in paths.items() if code != "en"})
        canonical = None
        for code, path in paths.items():
            with self.subTest(language=code):
                self.assertTrue(path.is_file(), str(path.relative_to(ROOT)))
                if not path.is_file():
                    continue
                lines = [line for line in path.read_text().splitlines()
                         if f"[English]({BASE}README.md)" in line]
                self.assertEqual(len(lines), 1)
                if len(lines) != 1:
                    continue
                line = lines[0]
                expected = []
                for language, label in LANGUAGES.items():
                    relative = paths[language].relative_to(ROOT).as_posix()
                    link = f"[{label}]({BASE}{relative})"
                    expected.append(f"**{link}**" if language == code else link)
                    self.assertTrue(paths[language].is_file())
                self.assertEqual(line, " · ".join(expected))
                # Current-language emphasis is the only intentional variation.
                normalized = line.replace("**", "")
                if canonical is None:
                    canonical = normalized
                self.assertEqual(normalized, canonical)

    def test_all_relative_links_and_images(self):
        for path in readmes().values():
            with self.subTest(readme=path.relative_to(ROOT)):
                self.assertEqual(missing_local_links(path), [])

    def test_fenced_code_is_byte_identical(self):
        paths = readmes()
        expected = fenced_blocks(paths["en"].read_bytes())
        self.assertTrue(expected)
        for code, path in paths.items():
            with self.subTest(language=code):
                self.assertEqual(fenced_blocks(path.read_bytes()), expected)

    def test_structure_and_shared_assets(self):
        paths = readmes()
        source = paths["en"].read_text()
        heading_levels = re.findall(r"^(#{2,6}) ", source, re.M)
        source_assets = {p.resolve() for p in [ROOT / target for target in link_targets(source)
                                             if target.startswith(("brand/", "docs/images/"))]}
        for code, path in paths.items():
            with self.subTest(language=code):
                text = path.read_text()
                self.assertEqual(re.findall(r"^(#{2,6}) ", text, re.M), heading_levels)
                assets = {(path.parent / t).resolve() for t in link_targets(text)
                          if not urlsplit(t).scheme and Path(t).suffix in {".png", ".svg"}}
                self.assertEqual(assets, source_assets)

    def test_source_hash_warns_when_stale(self):
        current = blob_hash(readmes()["en"].read_bytes())
        for code, path in readmes().items():
            if code == "en":
                continue
            with self.subTest(language=code):
                matches = SOURCE.findall(path.read_text())
                self.assertEqual(len(matches), 1, "record the English git blob hash in one HTML comment")
                if len(matches) == 1 and matches[0] != current:
                    # Print directly: visible in unittest even when warnings are filtered.
                    print(f"WARNING: {path.relative_to(ROOT)} source-blob {matches[0]} "
                          f"is stale; English README.md is {current}", file=sys.stderr)

    def test_link_and_fence_parsing(self):
        sample = ('![a](../../docs/images/a.png)\n<img src="../../brand/lockup.svg">\n'
                  '<source srcset="a.png 1x, b.png 2x">\n'
                  '[guide][ref]\n[ref]: <../../CONTRIBUTING.md>\n'
                  '```sh\n[not a link](missing)\n```\n')
        self.assertEqual(link_targets(sample), ["../../brand/lockup.svg", "a.png", "b.png",
                                               "../../docs/images/a.png", "../../CONTRIBUTING.md"])
        self.assertEqual(fenced_blocks(b"~~~sh\necho hi\n~~~~\n"), [b"~~~sh\necho hi\n~~~~\n"])
        self.assertEqual(markdown_anchors("## A `flag`!\n## A `flag`!\n"),
                         {"a-flag", "a-flag-1"})
        with self.assertRaises(ValueError):
            fenced_blocks(b"```sh\nunterminated\n")


if __name__ == "__main__":
    unittest.main()
