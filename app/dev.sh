#!/bin/zsh
set -euo pipefail
cd "${0:A:h}"
open_app=${OPEN:-1}
while (( $# )); do
  case "$1" in
    --no-open) open_app=0; shift ;;
    *) print -u2 'usage: dev.sh [--no-open]'; exit 2 ;;
  esac
done

swift build --product Airship
bin_dir=$(swift build --product Airship --show-bin-path)
app_dest="${AIRSHIP_APP_DEST:-$HOME/Applications}"
mkdir -p "$app_dest"
dest="${app_dest:A}/Airship Dev.app"
executable="$dest/Contents/MacOS/Airship Dev"
cache="$PWD/.build/dev/$(print -rn -- "$dest" | shasum -a 256 | cut -d ' ' -f 1)"
mkdir -p "$cache" "$dest/Contents/MacOS" "$dest/Contents/Resources"
changed=0

sign_id=${AIRSHIP_DEV_SIGN_ID:-}
if [[ -z "$sign_id" ]]; then
  sign_id=$(security find-identity -v -p codesigning | awk '/"Apple Development:/ { print $2; exit }')
fi
sign_id=${sign_id:--}

pattern=$(print -r -- "$executable" | sed -e 's/[][\.*^$+?(){}|]/\\&/g')
/usr/bin/pkill -xf "$pattern" || true
for attempt in {1..50}; do
  /usr/bin/pgrep -xf "$pattern" >/dev/null || break
  sleep 0.1
done
if /usr/bin/pgrep -xf "$pattern" >/dev/null; then
  print -u2 'Airship Dev did not quit'; exit 1
fi

digest=$(shasum -a 256 "$bin_dir/Airship" | cut -d ' ' -f 1)
if [[ ! -f "$executable" || "$digest" != "$(cat "$cache/executable" 2>/dev/null || true)" ]]; then
  cp "$bin_dir/Airship" "$executable"
  changed=1
fi

sync_resources() {
  local updates
  updates=$(rsync -a --checksum --itemize-changes "$@")
  if [[ -n "$updates" ]]; then changed=1; fi
}
sync_resources Resources/Airship.icns Resources/Terminal-Licenses.txt Resources/THIRD_PARTY_NOTICES.txt "$dest/Contents/Resources/"
sync_resources --delete --exclude .gitkeep --exclude .DS_Store Resources/AppIcons/ "$dest/Contents/Resources/AppIcons/"
version=$(sed -n 's/^version = "\([^"]*\)"$/\1/p' ../Cargo.toml)
build_number=$(git -C .. rev-list --count HEAD)
sed -e 's|@APP_NAME@|Airship Dev|g' -e 's|@BUNDLE_ID@|party.airship.app.dev|g' \
    -e "s|@VERSION@|$version|g" -e "s|@BUILD@|$build_number|g" -e 's|@CLI_VERSION@||g' Info.plist.in > "$cache/Info.plist"
/usr/libexec/PlistBuddy -c 'Delete :AirshipCLIVersion' "$cache/Info.plist"
if ! cmp -s "$cache/Info.plist" "$dest/Contents/Info.plist"; then
  cp "$cache/Info.plist" "$dest/Contents/Info.plist"
  changed=1
fi
if (( changed )) || [[ "$sign_id" != "$(cat "$cache/identity" 2>/dev/null || true)" ]] || ! codesign --verify --strict "$dest" 2>/dev/null; then
  codesign --force --sign "$sign_id" --timestamp=none "$dest"
  print -r -- "$digest" > "$cache/executable"
  print -r -- "$sign_id" > "$cache/identity"
fi
print "built $dest ($sign_id)"
if [[ "$open_app" != 0 ]]; then
  open --stdin /dev/null --env "AIRSHIP_MOCK=${MOCK:-${AIRSHIP_MOCK:-0}}" --env "AIRSHIP_FIXTURES=$PWD/Fixtures" "$dest"
fi
