#!/bin/sh
set -eu
app=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/airship-fixtures.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
swiftc -parse-as-library "$app/Tools/GenerateFixtures.swift" -o "$work/generate"
"$work/generate" "$@" </dev/null
