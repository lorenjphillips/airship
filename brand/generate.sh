#!/bin/sh
# All deliverable paths come from the app's canonical geometry; never trace a raster.
set -eu
repo=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
brand_work=$(mktemp -d "${TMPDIR:-/tmp}/airship-brand.XXXXXXXX")
trap 'rm -rf "$brand_work"' EXIT
swiftc -O "$repo/app/Icon/Mark.swift" "$repo/app/Icon/export.swift" -o "$brand_work/export"
"$brand_work/export" "${1:-$repo/brand}"
if [ "$#" -eq 0 ]; then (cd "$repo" && cargo xtask release brand); fi
