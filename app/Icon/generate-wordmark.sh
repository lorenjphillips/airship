#!/bin/sh
set -eu
repo=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
: "${AIRSHIP_WORDMARK_FONT:?set AIRSHIP_WORDMARK_FONT to the licensed Manrope variable TTF or OTF}"
[ -f "$AIRSHIP_WORDMARK_FONT" ] || { echo 'Manrope font file is unavailable' >&2; exit 2; }
swift "$repo/app/Icon/wordmark.swift" "$AIRSHIP_WORDMARK_FONT" "$repo/app/Icon/wordmark.json" "$repo/app/Icon/Mark.swift"
"$repo/brand/generate.sh"
