#!/usr/bin/env python3
"""The release version has one source: `airship.VERSION`.

    python3 packaging/version.py              print the version
    python3 packaging/version.py --check TAG  exit 1 unless TAG == "v" + VERSION
    python3 packaging/version.py --sync       rewrite the derived copies (the Claude plugin manifest)

Release tags, the zipapp, the plugin manifest and the Mac app bundle (`AIRSHIP_VERSION` in
app/build.sh) all derive from it; `tests/unit/test_packaging.py` fails when a copy drifts.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from airship import VERSION  # noqa: E402

PLUGIN_MANIFEST = ROOT / "integrations/claude-plugin/.claude-plugin/plugin.json"


def derived() -> dict[Path, str]:
    """Files that carry a copy of the version and the value they hold."""
    manifest = json.loads(PLUGIN_MANIFEST.read_text())
    return {PLUGIN_MANIFEST: str(manifest.get("version", ""))}


def sync() -> list[Path]:
    """Rewrite every derived copy to VERSION; returns the files that changed."""
    changed = []
    manifest = json.loads(PLUGIN_MANIFEST.read_text())
    if manifest.get("version") != VERSION:
        manifest["version"] = VERSION
        PLUGIN_MANIFEST.write_text(json.dumps(manifest, indent=2) + "\n")
        changed.append(PLUGIN_MANIFEST)
    return changed


def check_tag(tag: str) -> str | None:
    """None when `tag` names VERSION, else the mismatch message."""
    if tag == "v" + VERSION:
        return None
    return f"VERSION {VERSION} (airship/__init__.py) does not match tag {tag}; tag v{VERSION} or bump VERSION"


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--check", metavar="TAG", help="fail unless TAG is v<VERSION>")
    ap.add_argument("--sync", action="store_true", help="rewrite the derived copies")
    a = ap.parse_args(argv)
    if a.check:
        problem = check_tag(a.check)
        if problem:
            print(problem, file=sys.stderr)
            return 1
        print(f"tag {a.check} matches VERSION")
        return 0
    if a.sync:
        for path in sync():
            print(f"updated {path.relative_to(ROOT)}")
        return 0
    print(VERSION)
    return 0


if __name__ == "__main__":
    sys.exit(main())
