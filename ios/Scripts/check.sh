#!/bin/sh
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/airship-ios-check.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/home" "$work/airship"
export HOME="$work/home" CFFIXED_USER_HOME="$work/home" AIRSHIP_HOME="$work/airship" AIRSHIP_TEST_NO_SERVICES=1
export CLANG_MODULE_CACHE_PATH="$work/clang-cache" SWIFTPM_MODULECACHE_OVERRIDE="$work/swift-cache"
[ -x /usr/bin/sandbox-exec ] || { echo 'PENDING: native containment unavailable' >&2; exit 77; }
profile="(version 1)(allow default)(deny network*)(deny file-write*)(allow file-write* (subpath \"$work\"))(deny process-exec (literal \"/bin/launchctl\") (literal \"/usr/bin/systemctl\"))"
run() {
  /usr/bin/sandbox-exec -p "$profile" "$@" </dev/null &
  child=$!
  (sleep 240; kill -TERM "$child" 2>/dev/null || true) &
  guard=$!
  result=0
  wait "$child" || result=$?
  kill -TERM "$guard" 2>/dev/null || true
  wait "$guard" 2>/dev/null || true
  return "$result"
}
cd "$root"
run swiftc -parse-as-library Scripts/CheckProject.swift -o "$work/check-project"
run "$work/check-project"
run swift run --jobs 2 --scratch-path "$work/build" --cache-path "$work/cache" --config-path "$work/config" --security-path "$work/security" --disable-sandbox AirshipMobileChecks
run swiftc -frontend -parse App/*.swift
printf '%s\n' 'Local checks passed. Native iOS compilation and device UI validation require Xcode.'
