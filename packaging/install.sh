#!/bin/sh
set -eu
umask 077
release=${AIRSHIP_RELEASE_URL:-https://github.com/lorenjphillips/airship/releases/latest/download}
initialize=1
schedule=1
while [ "$#" -gt 0 ]; do
  case "$1" in
    --from) [ "$#" -ge 2 ] && [ -n "$2" ] || { echo '--from needs a release directory or HTTPS URL' >&2; exit 2; }; release=$2; shift 2 ;;
    --no-init) initialize=0; shift ;;
    --no-scheduler) schedule=0; shift ;;
    -h|--help) echo 'Usage: install.sh [--from DIR_OR_HTTPS_URL] [--no-init] [--no-scheduler]'; exit 0 ;;
    *) echo "Unknown installer option: $1" >&2; exit 2 ;;
  esac
done
case "$(uname -s):$(uname -m)" in
  Darwin:arm64|Darwin:aarch64) asset=airship-macos-arm64 ;;
  Darwin:x86_64) asset=airship-macos-x86_64 ;;
  Linux:x86_64|Linux:amd64) asset=airship-linux-x86_64 ;;
  Linux:aarch64|Linux:arm64) asset=airship-linux-aarch64 ;;
  *) echo 'Unsupported platform; build the native binary for this host.' >&2; exit 1 ;;
esac
root=${AIRSHIP_HOME:-"$HOME/.airship"}
case "$root" in
  '~') root=$HOME ;;
  '~/'*) root=$HOME/${root#\~/} ;;
esac
case "$root" in /*) ;; *) echo 'AIRSHIP_HOME must be absolute.' >&2; exit 2 ;; esac
[ -n "$release" ] || { echo 'The release location is empty.' >&2; exit 2; }
if [ "${AIRSHIP_TEST_NO_SERVICES:-}" = 1 ] && [ "$initialize" = 1 ] && [ "$schedule" = 1 ]; then
  echo 'Service registration is disabled; use --no-scheduler or --no-init.' >&2
  exit 1
fi
tmp=$(mktemp -d "${TMPDIR:-/tmp}/airship-install.XXXXXXXX")
install_tmp=
trap 'rm -rf "$tmp"; if [ -n "$install_tmp" ]; then rm -f "$install_tmp"; fi' EXIT HUP INT TERM
case "$release" in
  https://*)
    release=${release%/}
    for file in "$asset" SHA256SUMS; do
      if command -v curl >/dev/null 2>&1; then
        curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
          --connect-timeout 15 --max-time 300 "$release/$file" -o "$tmp/$file" </dev/null
      elif command -v wget >/dev/null 2>&1; then
        wget --https-only --timeout=30 --tries=1 -q -O "$tmp/$file" "$release/$file" </dev/null
      else
        echo 'Install curl or wget, or pass --from with a local release directory.' >&2
        exit 1
      fi
    done
    ;;
  *://*) echo 'Release URLs must use HTTPS.' >&2; exit 2 ;;
  *)
    [ -d "$release" ] || { echo 'Release directory does not exist.' >&2; exit 1; }
    if [ ! -f "$release/$asset" ] && [ -f "$release/airship" ]; then asset=airship; fi
    cp "$release/$asset" "$tmp/$asset"
    cp "$release/SHA256SUMS" "$tmp/SHA256SUMS"
    ;;
esac
expected=$(awk -v asset="$asset" '$2 == asset && NF == 2 {count++; hash=$1} END {if (count == 1 && length(hash) == 64 && hash !~ /[^0-9a-fA-F]/) print tolower(hash); else exit 1}' "$tmp/SHA256SUMS") || {
  echo 'Release checksum is missing, duplicated or malformed.' >&2; exit 1;
}
if command -v sha256sum >/dev/null 2>&1; then
  actual=$(sha256sum "$tmp/$asset" | awk '{print $1}')
elif command -v shasum >/dev/null 2>&1; then
  actual=$(shasum -a 256 "$tmp/$asset" | awk '{print $1}')
else
  echo 'A SHA256 utility is required (sha256sum or shasum).' >&2
  exit 1
fi
[ "$actual" = "$expected" ] || { echo 'Release checksum mismatch; nothing installed.' >&2; exit 1; }
[ ! -L "$root" ] && [ ! -L "$root/bin" ] || { echo 'Install directories must not be symlinks.' >&2; exit 1; }
mkdir -p "$root/bin"
install_tmp=$(mktemp "$root/bin/.airship.XXXXXXXX")
cp "$tmp/$asset" "$install_tmp"
chmod 755 "$install_tmp"
mv -f "$install_tmp" "$root/bin/airship"
install_tmp=
printf 'Installed %s\n' "$root/bin/airship"
if [ "$initialize" = 1 ]; then
  set --
  if [ -f "$root/host.json" ] && [ ! -f "$root/config.json" ]; then set -- --host-mode; fi
  if [ "$schedule" = 0 ]; then set -- "$@" --no-scheduler; fi
  "$root/bin/airship" init "$@" </dev/null
fi
printf 'Add this directory to PATH: %s\n' "$root/bin"
