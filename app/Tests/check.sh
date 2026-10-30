#!/bin/sh
set -eu
app=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/airship-client-check.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/home" "$work/airship"
export HOME="$work/home" CFFIXED_USER_HOME="$work/home" AIRSHIP_HOME="$work/airship"
export AIRSHIP_TEST_NO_SERVICES=1 AIRSHIP_TEST_CONTAINED=1 AIRSHIP_APP_ICONS="$app/Resources/AppIcons"
export CLANG_MODULE_CACHE_PATH="$work/clang-cache" SWIFTPM_MODULECACHE_OVERRIDE="$work/swift-cache"
[ -x /usr/bin/sandbox-exec ] || { echo 'PENDING: native containment unavailable' >&2; exit 77; }
profile="(version 1)(allow default)(deny network*)(deny file-write*)(allow file-write* (subpath \"$work\"))(deny process-exec (literal \"/bin/launchctl\") (literal \"/usr/bin/systemctl\"))"
if [ "${1:-}" = swiftpm ]; then
  shift
  /usr/bin/sandbox-exec -p "$profile" swift test --package-path "$app" --scratch-path "$work/build" --cache-path "$work/cache" --config-path "$work/config" --security-path "$work/security" --disable-sandbox --jobs 2 "$@" </dev/null
  exit $?
fi
swiftc -parse-as-library "$app/Tests/NativeChecks.swift" "$app/Tests/PreviewChecks.swift" "$app/Tests/DistributionChecks.swift" -o "$work/checks"
/usr/bin/sandbox-exec -p "$profile" "$work/checks" "$work" "${1:-harnesses}" </dev/null
