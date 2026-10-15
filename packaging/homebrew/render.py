#!/usr/bin/env python3
"""Render the Homebrew templates in this directory for one release. Stdlib only.

    python3 packaging/homebrew/render.py --version 1.0.0 --pyz dist/airship.pyz --dmg Airship-1.0.0.dmg --out dist/

Writes `agentairship.rb` (the CLI formula, from the zipapp's sha) and `airship.rb` (the Mac app
cask, from the DMG's sha). Either input may be omitted to render only the other. Placeholders:
@VERSION@, @SHA256@ (pyz), @DMG_SHA256@, @HOMEPAGE@, @REPO@ (the GitHub `owner/name`, from
--repo or $GITHUB_REPOSITORY) and @RELEASE_URL@ (the tag's download base). The templates are read
from this directory and nothing else is executed.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import re
from pathlib import Path

HERE = Path(__file__).resolve().parent
HOMEPAGE = "https://airship.party"
VERSION_RE = re.compile(r"^[0-9]+(\.[0-9]+)*([A-Za-z0-9.+-]*)$")
REPO_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]*/[A-Za-z0-9][A-Za-z0-9._-]*$")


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def render(template: str, values: dict[str, str]) -> str:
    out = template
    for key, value in values.items():
        out = out.replace("@" + key + "@", value)
    left = re.findall(r"@[A-Z_]+@", out)
    if left:
        raise ValueError("unrendered placeholders: " + ", ".join(sorted(set(left))))
    return out


def values(version: str, repo: str, pyz_sha: str | None, dmg_sha: str | None) -> dict[str, str]:
    if not VERSION_RE.match(version):
        raise ValueError(f"not a release version: {version!r}")
    if not REPO_RE.match(repo):
        raise ValueError(f"not a GitHub owner/name: {repo!r}")
    out = {"VERSION": version, "HOMEPAGE": HOMEPAGE, "REPO": repo,
           "RELEASE_URL": f"https://github.com/{repo}/releases/download/v{version}"}
    if pyz_sha:
        out["SHA256"] = pyz_sha
    if dmg_sha:
        out["DMG_SHA256"] = dmg_sha
    return out


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Render the Homebrew formula and cask for a release.")
    ap.add_argument("--version", required=True, help="release version without the leading v")
    ap.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY", ""), help="GitHub owner/name (default: $GITHUB_REPOSITORY)")
    ap.add_argument("--pyz", type=Path, help="dist/airship.pyz (renders agentairship.rb)")
    ap.add_argument("--dmg", type=Path, help="Airship-<version>.dmg (renders airship.rb)")
    ap.add_argument("--out", type=Path, default=Path("dist"))
    a = ap.parse_args(argv)
    if not a.pyz and not a.dmg:
        ap.error("pass --pyz and/or --dmg")
    if a.dmg and a.dmg.name != f"Airship-{a.version}.dmg":
        ap.error(f"the DMG must be named Airship-{a.version}.dmg to match the cask url")
    if not a.repo:
        ap.error("pass --repo owner/name or set GITHUB_REPOSITORY")
    v = values(a.version, a.repo, sha256(a.pyz) if a.pyz else None, sha256(a.dmg) if a.dmg else None)
    a.out.mkdir(parents=True, exist_ok=True)
    for template, needs in (("agentairship.rb.in", a.pyz), ("airship.rb.in", a.dmg)):
        if not needs:
            continue
        target = a.out / template[: -len(".in")]
        target.write_text(render((HERE / template).read_text(), v))
        print(target)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
