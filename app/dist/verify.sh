#!/bin/zsh
# Verify a staged, signed Airship.app or a DMG before it ships.
#   dist/verify.sh [--unsigned] [--archs "arm64 x86_64"] <Airship.app|file.dmg>
# Checks: codesign --verify --deep --strict; hardened runtime; the expected bundle id and Info.plist keys; the
# bundled CLI (airship matches SHA256SUMS, AirshipCLIVersion matches the app version); no code other than the
# main executable; every requested slice. Signed mode also demands a Developer ID authority, Gatekeeper
# acceptance (spctl) and a stapled ticket; a DMG is mounted and its app checked the same way.
set -euo pipefail
source "${0:A:h}/common.sh"
unsigned=0 archs="${AIRSHIP_ARCHS:-$(uname -m)}"
while (( $# > 1 )); do
  case "$1" in
    --unsigned) unsigned=1; shift ;;
    --archs) [[ -n "${2:-}" ]] || die 'usage: verify.sh [--unsigned] [--archs "arm64 x86_64"] <Airship.app|file.dmg>'; archs=$2; shift 2 ;;
    *) die 'usage: verify.sh [--unsigned] [--archs "arm64 x86_64"] <Airship.app|file.dmg>' ;;
  esac
done
[[ $# -eq 1 && -e "${1:-}" ]] || die 'usage: verify.sh [--unsigned] [--archs "arm64 x86_64"] <Airship.app|file.dmg>'
target="${1:A}"
expected_id="${AIRSHIP_BUNDLE_ID:-party.airship.app}"
failures=0
fail() { print -u2 -- "FAIL: $*"; failures=$(( failures + 1 )) }
pass() { print -- "ok: $*" }

verify_app() {
  local app=$1 executable version cli_version key value
  codesign --verify --deep --strict --verbose=2 "$app" 2>&1 && pass "codesign --verify --deep --strict" || fail "codesign --verify $app"
  local details; details=$(codesign -dv --verbose=2 "$app" 2>&1 || true)
  [[ "$details" == *"flags=0x"*"(runtime"* || "$details" == *",runtime"* ]] && pass "hardened runtime" || fail "hardened runtime flag missing: ${${(f)details}[(r)flags=*]:-no flags line}"
  [[ "$(plist_get "$app" CFBundleIdentifier)" == "$expected_id" ]] && pass "bundle id $expected_id" || fail "bundle id is $(plist_get "$app" CFBundleIdentifier), expected $expected_id"
  for key in CFBundleShortVersionString CFBundleVersion AirshipCLIVersion LSApplicationCategoryType NSHumanReadableCopyright CFBundleInfoDictionaryVersion; do
    [[ -n "$(plist_get "$app" "$key")" ]] || fail "Info.plist lacks $key"
  done
  [[ "$(plist_get "$app" LSMinimumSystemVersion)" == 15.0 ]] || fail "LSMinimumSystemVersion is not 15.0"
  version=$(app_version "$app"); cli_version=$(plist_get "$app" AirshipCLIVersion)
  [[ "$version" == "$cli_version" ]] && pass "app and bundled CLI version $version" || fail "app version $version but bundled CLI $cli_version"
  for value in airship SHA256SUMS install.sh; do [[ -f "$app/Contents/Resources/cli/$value" ]] || fail "missing Contents/Resources/cli/$value"; done
  (cd "$app/Contents/Resources/cli" && shasum -a 256 -c SHA256SUMS >/dev/null 2>&1) && pass "bundled airship matches SHA256SUMS" || fail "bundled airship does not match SHA256SUMS"
  [[ -x "$app/Contents/Resources/cli/airship" ]] || fail "native CLI is not executable"
  codesign --verify --strict "$app/Contents/Resources/cli/airship" || fail "native CLI signature"
  lipo "$app/Contents/Resources/cli/airship" -verify_arch ${=archs} || fail "native CLI architecture"
  executable=$(app_executable "$app")
  local extra; extra=$(find "$app" -type f \( -perm +111 -o -name '*.dylib' -o -name '*.so' \) ! -path "$executable" ! -path "$app/Contents/Resources/cli/airship")
  [[ -z "$extra" ]] && pass "only app and native CLI code" || fail "unexpected code in the bundle: ${(f)extra}"
  local present; present=$(lipo -archs "$executable")
  for value in ${=archs}; do [[ " $present " == *" $value "* ]] && pass "slice $value" || fail "missing slice $value (have: $present)"; done
  if (( ! unsigned )); then
    [[ "$details" == *"Authority=Developer ID Application"* ]] && pass "Developer ID authority" || fail "not signed with a Developer ID Application certificate"
    [[ "$details" == *"TeamIdentifier="* && "$details" != *"TeamIdentifier=not set"* ]] || fail "no team identifier"
    spctl -a -vv -t exec "$app" 2>&1 && pass "spctl accepts the app" || fail "Gatekeeper rejects $app"
    xcrun stapler validate "$app" >/dev/null 2>&1 && pass "stapled ticket on the app" || fail "no stapled ticket on $app"
  fi
}

if [[ "$target" == *.dmg ]]; then
  codesign --verify --strict --verbose=2 "$target" 2>&1 && pass "DMG signature" || fail "DMG signature"
  mount=$(mktemp -d "${TMPDIR:-/tmp}/airship-verify.XXXXXXXX")
  hdiutil attach -nobrowse -readonly -noautoopen -mountpoint "$mount" -quiet "$target"
  trap 'hdiutil detach "$mount" -quiet || hdiutil detach "$mount" -force -quiet; rmdir "$mount" 2>/dev/null' EXIT
  [[ -L "$mount/Applications" && "$(readlink "$mount/Applications")" == /Applications ]] && pass "Applications link" || fail "no Applications link in the DMG"
  apps=("$mount"/*.app(N))
  (( ${#apps} == 1 )) || fail "expected one .app in the DMG, found ${#apps}"
  for app in "${apps[@]}"; do verify_app "$app"; done
  if (( ! unsigned )); then
    spctl -a -vv -t open --context context:primary-signature "$target" 2>&1 && pass "spctl accepts the DMG" || fail "Gatekeeper rejects $target"
    xcrun stapler validate "$target" >/dev/null 2>&1 && pass "stapled ticket on the DMG" || fail "no stapled ticket on $target"
  fi
else
  verify_app "$target"
fi
(( failures == 0 )) || die "$failures check(s) failed for $target"
print "verified $target"
