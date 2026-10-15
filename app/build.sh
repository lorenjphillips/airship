#!/bin/zsh
# Build Airship.app with the matching airship CLI inside it.
#   ./build.sh [--no-open]     developer install: stage, sign, replace $AIRSHIP_APP_DEST/Airship.app, relaunch
#   ./build.sh --stage <dir>   distribution: stage <dir>/Airship.app unsigned and stop; dist/ signs and packages it
#   --icon                     regenerate Resources/Airship.icns with Icon/render.swift first
# Environment (docs/spec/app.md §16): AIRSHIP_APP_NAME, AIRSHIP_BUNDLE_ID, AIRSHIP_APP_DEST, AIRSHIP_VERSION,
# AIRSHIP_BUILD_NUMBER, AIRSHIP_ARCHS, AIRSHIP_PYTHON, AIRSHIP_CLI_DIST, MACOS_SIGN_IDENTITY (then AIRSHIP_SIGN_ID).
set -euo pipefail
cd "$(dirname "$0")"
usage() { print -u2 'usage: build.sh [--no-open] [--icon] | build.sh --stage <dir> [--icon]'; exit 2; }
mode=install open_app=1 render_icon=0 stage_dir=
while (( $# )); do
  case "$1" in
    --no-open) open_app=0; shift ;;
    --stage) [[ $# -ge 2 && -n "$2" ]] || usage; mode=stage; stage_dir=$2; shift 2 ;;
    --icon) render_icon=1; shift ;;
    *) usage ;;
  esac
done

app_name="${AIRSHIP_APP_NAME:-Airship}"
bundle_id="${AIRSHIP_BUNDLE_ID:-party.airship.app}"
app_dest="${AIRSHIP_APP_DEST:-$HOME/Applications}"
version="${AIRSHIP_VERSION:-$(sed -n 's/^VERSION = "\([^"]*\)"$/\1/p' ../airship/__init__.py)}"
build_number="${AIRSHIP_BUILD_NUMBER:-$(git -C .. rev-list --count HEAD 2>/dev/null || print 1)}"
archs="${AIRSHIP_ARCHS:-$(uname -m)}"
sign_id="${MACOS_SIGN_IDENTITY:-${AIRSHIP_SIGN_ID:--}}"
# The values are substituted into Info.plist.in with sed, so they must stay plain.
[[ "$app_name" =~ '^[A-Za-z0-9][A-Za-z0-9 ._-]*$' ]] || { print -u2 "invalid app name: $app_name"; exit 2; }
[[ "$bundle_id" =~ '^[A-Za-z0-9][A-Za-z0-9.-]*$' ]] || { print -u2 "invalid bundle id: $bundle_id"; exit 2; }
[[ "$version" =~ '^[0-9][A-Za-z0-9.+-]*$' ]] || { print -u2 "invalid version: $version"; exit 2; }
[[ "$build_number" =~ '^[0-9]+(\.[0-9]+)*$' ]] || { print -u2 "invalid build number: $build_number"; exit 2; }

# A Python 3.12+ for building and checking the bundled CLI, never Apple's developer-tools stub.
find_python() {
  local candidate resolved
  for candidate in "${AIRSHIP_PYTHON:-}" python3.14 python3.13 python3.12 python3; do
    [[ -n "$candidate" ]] || continue
    resolved=$(command -v "$candidate" 2>/dev/null) || { [[ -z "${AIRSHIP_PYTHON:-}" ]] && continue; return 1; }
    if [[ "$resolved" == /usr/bin/python3 ]] && ! xcode-select -p >/dev/null 2>&1; then continue; fi
    if "$resolved" -c 'import sys; sys.exit(sys.version_info < (3, 12))' </dev/null 2>/dev/null; then print -r -- "$resolved"; return 0; fi
    [[ -n "${AIRSHIP_PYTHON:-}" ]] && return 1
  done
  return 1
}
python=$(find_python) || { print -u2 'need Python 3.12+ (set AIRSHIP_PYTHON=/path/to/python3.12)'; exit 1; }

if (( render_icon )); then mkdir -p .build && swiftc -O -o .build/render-icon Icon/Mark.swift Icon/render.swift && .build/render-icon; fi

# 1. Build: thin for the host by default, universal when AIRSHIP_ARCHS names both slices (needs Xcode).
arch_flags=()
if [[ " $archs " == *" arm64 "* && " $archs " == *" x86_64 "* ]]; then arch_flags=(--arch arm64 --arch x86_64); fi
swift build -c release "${arch_flags[@]}"
bin_dir="$(swift build -c release "${arch_flags[@]}" --show-bin-path)"

# 2. Stage the bundle.
if [[ "$mode" == stage ]]; then mkdir -p "$stage_dir"; stage="$(cd "$stage_dir" && pwd)/$app_name.app"; else stage="$PWD/.build/$app_name.app"; fi
rm -rf "$stage"
mkdir -p "$stage/Contents/MacOS" "$stage/Contents/Resources/cli"
cp "$bin_dir/Airship" "$stage/Contents/MacOS/$app_name"
cp Resources/Airship.icns Resources/Terminal-Licenses.txt Resources/THIRD_PARTY_NOTICES.txt "$stage/Contents/Resources/"
for resource_bundle in "$bin_dir"/*.bundle(N); do
  cp -R "$resource_bundle" "$stage/Contents/Resources/"
done
# Alternate app icons (system.md §4.4): everything under Resources/AppIcons/ ships at Contents/Resources/AppIcons/.
# SwiftPM stores the symlinked resource as a link inside its bundle; the staged copy gets the real files there too.
if [[ -d Resources/AppIcons ]]; then
  rm -rf "$stage/Contents/Resources/AppIcons" "$stage"/Contents/Resources/*_Airship.bundle/AppIcons(N)
  mkdir -p "$stage/Contents/Resources/AppIcons"
  cp -R Resources/AppIcons/. "$stage/Contents/Resources/AppIcons/"
  find "$stage/Contents/Resources/AppIcons" \( -name .gitkeep -o -name .DS_Store \) -delete
  for resource_bundle in "$stage"/Contents/Resources/*_Airship.bundle(N); do
    cp -R "$stage/Contents/Resources/AppIcons" "$resource_bundle/AppIcons"
  done
fi

# 3. Bundle the matching CLI: airship.pyz + SHA256SUMS (AIRSHIP_CLI_DIST, else a fresh `make zipapp`) and install.sh.
if [[ -n "${AIRSHIP_CLI_DIST:-}" ]]; then
  cli_dist="$AIRSHIP_CLI_DIST"
else
  make -C .. zipapp "PYTHON=$python" >/dev/null
  cli_dist=../dist
fi
[[ -f "$cli_dist/airship.pyz" && -f "$cli_dist/SHA256SUMS" ]] || { print -u2 "no airship.pyz and SHA256SUMS in $cli_dist"; exit 1; }
cp "$cli_dist/airship.pyz" "$cli_dist/SHA256SUMS" ../install.sh "$stage/Contents/Resources/cli/"
chmod 644 "$stage/Contents/Resources/cli/"*
(cd "$stage/Contents/Resources/cli" && shasum -a 256 -c SHA256SUMS >/dev/null) || { print -u2 'bundled airship.pyz does not match SHA256SUMS'; exit 1; }
cli_check=$(mktemp -d "${TMPDIR:-/tmp}/airship-build.XXXXXXXX")
cli_version=$(AIRSHIP_HOME="$cli_check" HOME="$cli_check" "$python" -I "$stage/Contents/Resources/cli/airship.pyz" version --json </dev/null \
  | "$python" -I -c 'import json,sys; print(json.loads(sys.stdin.read().splitlines()[-1])["data"]["version"])')
rm -rf "$cli_check"
if [[ "$cli_version" != "$version" ]]; then
  if [[ "$mode" == stage ]]; then print -u2 "bundled CLI reports $cli_version but the app version is $version"; exit 1; fi
  print "note: bundled CLI reports $cli_version; app version is $version"
fi

# 4. Info.plist from the template.
sed -e "s|@APP_NAME@|$app_name|g" -e "s|@BUNDLE_ID@|$bundle_id|g" -e "s|@VERSION@|$version|g" \
    -e "s|@BUILD@|$build_number|g" -e "s|@CLI_VERSION@|$cli_version|g" Info.plist.in > "$stage/Contents/Info.plist"
plutil -lint -s "$stage/Contents/Info.plist"
[[ "$mode" == install ]] || { print "staged $stage ($version build $build_number, CLI $cli_version, $archs)"; exit 0; }

# 5. Developer install: sign (ad-hoc unless an identity is set), replace the installed copy, relaunch.
if [[ "$sign_id" == - ]]; then
  dist/sign.sh --unsigned "$stage"
  print 'ad-hoc signature: macOS privacy grants reset on every rebuild; set MACOS_SIGN_IDENTITY to a stable identity'
else
  MACOS_SIGN_IDENTITY="$sign_id" dist/sign.sh "$stage"
fi
dest="$app_dest/$app_name.app"
# Match the app executable exactly, keeping the --tmux-server child owner alive.
pattern=$(printf '%s\n' "$dest/Contents/MacOS/$app_name" | sed -e 's/[][\.*^$+?(){}|]/\\&/g')
/usr/bin/pkill -xf "$pattern" || true
mkdir -p "$app_dest"
rm -rf "$dest"
cp -R "$stage" "$dest"
print "installed $dest ($version build $build_number, CLI $cli_version)"
if (( open_app )); then open "$dest"; fi
