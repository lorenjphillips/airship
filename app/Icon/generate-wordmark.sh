#!/bin/sh
# Rebuild the outlined Manrope wordmark. Requires macOS, Swift, Python and uv.
set -eu
repo=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
word_work=$(mktemp -d "${TMPDIR:-/tmp}/airship-wordmark.XXXXXXXX")
trap 'rm -rf "$word_work"' EXIT
uv run --with 'fonttools[woff]==4.68.0' --with 'brotli==1.2.1' --python 3.12 python - "$repo/app/Icon/Fonts/manrope-latin-variable.woff2" "$word_work/Manrope.ttf" <<'PY'
import sys
from fontTools.ttLib import TTFont
from fontTools.varLib.instancer import instantiateVariableFont
font = instantiateVariableFont(TTFont(sys.argv[1]), {'wght': 600}, inplace=True)
font.flavor = None
font.save(sys.argv[2])
PY
swift "$repo/app/Icon/wordmark.swift" "$word_work/Manrope.ttf" "$repo/app/Icon/wordmark.json"
python3 - "$repo" <<'PY'
import json, re, sys
from pathlib import Path
root = Path(sys.argv[1])
data = json.loads((root/'app/Icon/wordmark.json').read_text())
p = root/'app/Icon/Mark.swift'
s = p.read_text()
s = re.sub(r'static let size = CGSize\(width: [\d.]+, height: 18.3\)', f"static let size = CGSize(width: {data['width']:.5f}, height: 18.3)", s)
s = re.sub(r'static let baseline: CGFloat = [\d.]+', f"static let baseline: CGFloat = {data['baseline']:.5f}", s)
s = re.sub(r'static let outline = "[^"]*"', lambda m: f'static let outline = "{data["outline"]}"', s)
p.write_text(s)
PY
"$repo/brand/generate.sh"
