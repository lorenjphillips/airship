#!/bin/zsh
# Notarize a signed Airship.app or .dmg with notarytool (App Store Connect API key) and staple the ticket.
#   dist/notarize.sh <Airship.app|file.dmg>
# Needs NOTARY_KEY_ID, NOTARY_ISSUER_ID and NOTARY_KEY_P8_BASE64 (the .p8 contents, base64). Never prompts.
set -euo pipefail
source "${0:A:h}/common.sh"
[[ $# -eq 1 && -e "$1" ]] || die 'usage: notarize.sh <Airship.app|file.dmg>'
target="${1:A}"
require_env NOTARY_KEY_ID NOTARY_ISSUER_ID NOTARY_KEY_P8_BASE64
work=$(mktemp -d "${TMPDIR:-/tmp}/airship-notarize.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
print -r -- "$NOTARY_KEY_P8_BASE64" | base64 -d > "$work/AuthKey.p8"
chmod 600 "$work/AuthKey.p8"
key_args=(--key "$work/AuthKey.p8" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER_ID")

if [[ "$target" == *.dmg ]]; then
  upload="$target"
else
  upload="$work/${target:t:r}.zip"
  ditto -c -k --keepParent "$target" "$upload"
fi
xcrun notarytool submit "$upload" "${key_args[@]}" --wait --timeout "${AIRSHIP_NOTARY_TIMEOUT:-45m}" --output-format json > "$work/result.json" || true
notary_status=$(plutil -extract status raw -o - "$work/result.json" 2>/dev/null || print unknown)
submission=$(plutil -extract id raw -o - "$work/result.json" 2>/dev/null || print '')
if [[ "$notary_status" != Accepted ]]; then
  print -u2 "notarization of $target: $notary_status"
  [[ -z "$submission" ]] || xcrun notarytool log "$submission" "${key_args[@]}" >&2 || true
  exit 1
fi
xcrun stapler staple "$target"
xcrun stapler validate "$target"
print "notarized and stapled $target ($submission)"
