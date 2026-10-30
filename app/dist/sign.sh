#!/bin/zsh
# Sign a staged Airship.app (or a .dmg) inside-out with hardened runtime, never --deep.
#   dist/sign.sh <Airship.app|file.dmg>              Developer ID: MACOS_SIGN_IDENTITY, with the certificate
#                                                   from MACOS_CERT_P12_BASE64/MACOS_CERT_PASSWORD imported once
#                                                   into a temporary keychain when they are set (CI)
#   dist/sign.sh --unsigned <Airship.app|file.dmg>   ad-hoc, no timestamp, still hardened: a clearly labeled dry run
#   dist/sign.sh --cleanup                           delete the temporary keychain
set -euo pipefail
source "${0:A:h}/common.sh"
unsigned=0
case "${1:-}" in
  --unsigned) unsigned=1; shift ;;
  --cleanup)
    if [[ -f "$keychain" ]]; then security delete-keychain "$keychain"; print "deleted $keychain"; fi
    exit 0 ;;
esac
[[ $# -eq 1 && -e "$1" ]] || die 'usage: sign.sh [--unsigned] <Airship.app|file.dmg> | sign.sh --cleanup'
target="${1:A}"

import_certificate() {
  [[ -f "$keychain" ]] && return 0
  require_env MACOS_CERT_PASSWORD
  local work password
  work=$(mktemp -d "${TMPDIR:-/tmp}/airship-sign.XXXXXXXX")
  trap 'rm -rf "$work"' EXIT
  password=$(head -c 24 /dev/urandom | base64 | tr -d '/+=')
  print -r -- "$MACOS_CERT_P12_BASE64" | base64 -d > "$work/identity.p12"
  chmod 600 "$work/identity.p12"
  security create-keychain -p "$password" "$keychain"
  security set-keychain-settings -lut 21600 "$keychain"
  security unlock-keychain -p "$password" "$keychain"
  security import "$work/identity.p12" -k "$keychain" -P "$MACOS_CERT_PASSWORD" -f pkcs12 -T /usr/bin/codesign -T /usr/bin/security >/dev/null
  security set-key-partition-list -S 'apple-tool:,apple:,codesign:' -s -k "$password" "$keychain" >/dev/null
  security list-keychains -d user -s "$keychain" ${(f)"$(security list-keychains -d user | tr -d '" ')"}
  rm -rf "$work"; trap - EXIT
}

if (( unsigned )); then
  identity=-
  common=(--force --options runtime)
  print "unsigned (ad-hoc) signature: this build is not distributable"
else
  require_env MACOS_SIGN_IDENTITY
  [[ -z "${MACOS_CERT_P12_BASE64:-}" ]] || import_certificate
  identity="$MACOS_SIGN_IDENTITY"
  common=(--force --options runtime --timestamp)
  if [[ -f "$keychain" ]]; then common+=(--keychain "$keychain"); fi
fi

if [[ "$target" == *.dmg ]]; then
  codesign "${common[@]}" --sign "$identity" "$target"
else
  [[ -f "$entitlements" ]] || die "missing $entitlements"
  executable=$(app_executable "$target")
  [[ -x "$executable" ]] || die "no main executable in $target"
  # Nested code first (there should be none; verify.sh enforces it), then the main executable via the bundle.
  find "$target/Contents" -type f \( -perm +111 -o -name '*.dylib' -o -name '*.so' \) ! -path "$executable" -print0 \
    | while IFS= read -r -d '' nested; do codesign "${common[@]}" --sign "$identity" "$nested"; done
  for bundle in "$target"/Contents/{Frameworks,PlugIns,XPCServices,Library}/*(N); do
    codesign "${common[@]}" --entitlements "$entitlements" --sign "$identity" "$bundle"
  done
  if [[ -x "$target/Contents/Resources/cli/airship" ]]; then
    (cd "$target/Contents/Resources/cli" && shasum -a 256 airship install.sh > SHA256SUMS)
  fi
  codesign "${common[@]}" --entitlements "$entitlements" --sign "$identity" "$target"
fi
codesign --verify --strict --verbose=2 "$target"
print "signed $target ($identity)"
