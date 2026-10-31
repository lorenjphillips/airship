#!/bin/sh
set -eu
app=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/airship-client-check.XXXXXXXX")
work=$(CDPATH= cd -- "$work" && pwd -P)
tag=${work##*.}
replacement=$(/usr/bin/getconf DARWIN_USER_TEMP_DIR)TemporaryItems
replacement=$(CDPATH= cd -- "$replacement" && pwd -P)
trap 'status=$?; find "$replacement" -maxdepth 1 -type d -name "NSIRD_*-${tag}_*" -exec rm -rf {} +; if [ "$status" -eq 0 ]; then rm -rf "$work"; else echo "Check evidence retained at $work" >&2; fi' EXIT
mkdir -p "$work/home" "$work/airship" "$work/tmp"
export TMPDIR="$work/tmp/"
export HOME="$work/home" CFFIXED_USER_HOME="$work/home" AIRSHIP_HOME="$work/airship"
export AIRSHIP_TEST_NO_SERVICES=1 AIRSHIP_TEST_CONTAINED=1 AIRSHIP_APP_ICONS="$app/Resources/AppIcons"
export CLANG_MODULE_CACHE_PATH="$work/clang-cache" SWIFTPM_MODULECACHE_OVERRIDE="$work/swift-cache"
[ -x /usr/bin/sandbox-exec ] || { echo 'PENDING: native containment unavailable' >&2; exit 77; }
profile="(version 1)(allow default)(deny network*)(deny file-write*)(allow file-write* (literal \"/dev/null\") (subpath \"$work\") (regex #\"^$replacement/NSIRD_[A-Za-z0-9._-]+-${tag}_[A-Za-z0-9]+(/.*)?$\"))(deny process-exec (literal \"/bin/launchctl\") (literal \"/usr/bin/systemctl\"))"
if [ "${1:-}" = swiftpm ] || [ "${1:-}" = build ]; then
  action=test
  [ "$1" != build ] || action=build
  shift
  /usr/bin/sandbox-exec -p "$profile" swift "$action" --package-path "$app" --scratch-path "$work/build" --cache-path "$work/cache" --config-path "$work/config" --security-path "$work/security" --disable-sandbox --jobs 2 "$@" </dev/null
  exit $?
fi
swiftc -parse-as-library "$app/Tests/NativeChecks.swift" "$app/Tests/PreviewChecks.swift" "$app/Tests/DistributionChecks.swift" -o "$work/checks-$tag"
/usr/bin/sandbox-exec -p "$profile" "$work/checks-$tag" "$work" "${1:-harnesses}" </dev/null
