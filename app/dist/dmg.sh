#!/bin/zsh
# Package a signed Airship.app as a DMG with an Applications link, then sign, notarize and staple the image.
#   dist/dmg.sh [--out <dir>] <Airship.app>              → <dir>/Airship-<version>.dmg, signed + notarized + stapled
#   dist/dmg.sh --unsigned [--out <dir>] <Airship.app>   → <dir>/Airship-unsigned.dmg, ad-hoc signed, no notarization
# <dir> defaults to the directory containing Airship.app. Prints the DMG path last.
set -euo pipefail
source "${0:A:h}/common.sh"
unsigned=0 out_dir=
while (( $# > 1 )); do
  case "$1" in
    --unsigned) unsigned=1; shift ;;
    --out) [[ -n "${2:-}" ]] || die 'usage: dmg.sh [--unsigned] [--out <dir>] <Airship.app>'; out_dir=$2; shift 2 ;;
    *) die 'usage: dmg.sh [--unsigned] [--out <dir>] <Airship.app>' ;;
  esac
done
[[ $# -eq 1 && -d "${1:-}" && "$1" == *.app ]] || die 'usage: dmg.sh [--unsigned] [--out <dir>] <Airship.app>'
app="${1:A}"
version=$(app_version "$app")
[[ -n "$version" ]] || die "no CFBundleShortVersionString in $app"
(( unsigned )) || require_env MACOS_SIGN_IDENTITY NOTARY_KEY_ID NOTARY_ISSUER_ID NOTARY_KEY_P8_BASE64
[[ -n "$out_dir" ]] || out_dir="${app:h}"
mkdir -p "$out_dir"
if (( unsigned )); then dmg="${out_dir:A}/Airship-unsigned.dmg"; else dmg="${out_dir:A}/Airship-$version.dmg"; fi

staging=$(mktemp -d "${TMPDIR:-/tmp}/airship-dmg.XXXXXXXX")
trap 'rm -rf "$staging"' EXIT
mkdir "$staging/Airship"
cp -R "$app" "$staging/Airship/"
ln -s /Applications "$staging/Airship/Applications"
rm -f "$dmg"
hdiutil create -volname Airship -srcfolder "$staging/Airship" -ov -format UDZO -fs HFS+ -quiet "$dmg"

if (( unsigned )); then
  "$dist_dir/sign.sh" --unsigned "$dmg"
  print 'unsigned DMG: not notarized, Gatekeeper will reject it; for local verification only'
else
  "$dist_dir/sign.sh" "$dmg"
  "$dist_dir/notarize.sh" "$dmg"
fi
print -r -- "$dmg"
