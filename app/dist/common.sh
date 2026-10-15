# Shared by app/dist/*.sh: source it, never run it. Everything here is env-driven and never prompts.
#   MACOS_SIGN_IDENTITY   "Developer ID Application: …" (or its SHA-1) for codesign
#   MACOS_CERT_P12_BASE64 base64 of the .p12 holding that identity; imported into a temporary keychain (CI)
#   MACOS_CERT_PASSWORD   the .p12 password
#   NOTARY_KEY_ID / NOTARY_ISSUER_ID / NOTARY_KEY_P8_BASE64   App Store Connect API key for notarytool
#   AIRSHIP_KEYCHAIN      where the temporary keychain lives (default: $RUNNER_TEMP or $TMPDIR)
dist_dir="${0:A:h}"
app_src="$dist_dir/.."
entitlements="$app_src/Airship.entitlements"
keychain="${AIRSHIP_KEYCHAIN:-${RUNNER_TEMP:-${TMPDIR:-/tmp}}/airship-signing.keychain-db}"

die() { print -u2 -- "$*"; exit 1 }

require_env() {
  local name
  for name in "$@"; do
    [[ -n "${(P)name:-}" ]] || die "Refusing to produce a signed release: $name is empty (sign.sh and dmg.sh take --unsigned for a clearly labeled unsigned build)"
  done
}

plist_get() { /usr/libexec/PlistBuddy -c "Print :$2" "$1/Contents/Info.plist" 2>/dev/null }
app_executable() { print -r -- "$1/Contents/MacOS/$(plist_get "$1" CFBundleExecutable)" }
app_version() { plist_get "$1" CFBundleShortVersionString }
