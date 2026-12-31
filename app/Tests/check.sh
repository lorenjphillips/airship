#!/bin/sh
set -eu
app=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/airship-client-check.XXXXXXXX")
work=$(CDPATH= cd -- "$work" && pwd -P)
tag=${work##*.}
retain_evidence() (
  rm -rf "$work/build" "$work/checks-$tag"
  mkdir "$work/.failed"
  echo "Check evidence retained at $work" >&2
  cd -P -- "${work%/*}"
  find -E . -maxdepth 1 -type d -regex './airship-client-check\.[a-zA-Z0-9]{8}' ! -name "${work##*/}" -user "$(id -u)" |
  while IFS= read -r dir; do
    [ -d "$dir/.failed" ] || continue
    stat -f '%Fm %N' "$dir/.failed"
  done | sort -rn | tail -n +3 | while read -r _ marker; do
    rm -rf "${marker%/.failed}"
  done
)
cleanup() {
  status=$?
  if [ -n "${replacement:-}" ]; then
    find "$replacement" -maxdepth 1 -type d -name "NSIRD_*-${tag}_*" -exec rm -rf {} + 2>/dev/null || true
  fi
  if [ -n "${AIRSHIP_CHECK_ARTIFACTS:-}" ] && [ -d "$work/viewer-shots" ]; then
    mkdir -p "$AIRSHIP_CHECK_ARTIFACTS" && cp -R "$work/viewer-shots/." "$AIRSHIP_CHECK_ARTIFACTS/" || status=1
  fi
  if [ "$status" -eq 0 ]; then
    rm -rf "$work"
  else
    retain_evidence
  fi
  exit "$status"
}
replacement=
trap cleanup EXIT
seed=${AIRSHIP_SWIFTPM_SEED:-}
for candidate in "$HOME"/Library/Caches/*.swiftpm; do [ -n "$seed" ] || [ ! -d "$candidate/repositories" ] || seed=$candidate; done
usertemp=$(CDPATH= cd -- "$(/usr/bin/getconf DARWIN_USER_TEMP_DIR)" && pwd -P)
replacement=$(CDPATH= cd -- "$usertemp/TemporaryItems" && pwd -P)
mkdir -p "$work/home" "$work/airship" "$work/tmp" "$app/.build/checks"
shared=$(CDPATH= cd -- "$app/.build/checks" && pwd -P)
mkdir -p "$shared/cache"
for kind in repositories artifacts; do
  [ -d "$shared/cache/$kind" ] || [ ! -d "$seed/$kind" ] || cp -Rc "$seed/$kind" "$shared/cache/$kind" 2>/dev/null || cp -R "$seed/$kind" "$shared/cache/$kind"
done
export TMPDIR="$work/tmp/"
export HOME="$work/home" CFFIXED_USER_HOME="$work/home" AIRSHIP_HOME="$work/airship"
export AIRSHIP_TEST_NO_SERVICES=1 AIRSHIP_TEST_CONTAINED=1 AIRSHIP_APP_ICONS="$app/Resources/AppIcons"
export AIRSHIP_CHECK_BUILD="$shared" CLANG_MODULE_CACHE_PATH="$shared/clang-cache" SWIFTPM_MODULECACHE_OVERRIDE="$shared/swift-cache"
[ -x /usr/bin/sandbox-exec ] || { echo 'PENDING: native containment unavailable' >&2; exit 77; }
profile="(version 1)(allow default)(deny network*)(deny file-write*)(allow file-write* (literal \"/dev/null\") (subpath \"$work\") (subpath \"$shared\") (regex #\"^$replacement/NSIRD_[A-Za-z0-9._-]+-${tag}_[A-Za-z0-9]+(/.*)?$\") (regex #\"^$replacement/NSIRD_(swift-build|swift-test|swift-package|SWBBuildService|xctest)_[A-Za-z0-9]+(/.*)?$\") (regex #\"^$usertemp/(swbuild\\.tmp|TemporaryDirectory)\\.[A-Za-z0-9]+(/.*)?$\"))(deny process-exec (literal \"/bin/launchctl\") (literal \"/usr/bin/systemctl\"))"
if [ "${1:-}" = dist ]; then
  profile="$profile(deny file-read* (subpath \"$(CDPATH= cd -- "$app" && pwd -P)/.build\"))"
  export AIRSHIP_BUILD_READS_DENIED=1
  unset AIRSHIP_APP_ICONS
fi
if [ "${1:-}" = swiftpm ] || [ "${1:-}" = build ]; then
  action=test
  [ "$1" != build ] || action=build
  shift
  /usr/bin/sandbox-exec -p "$profile" swift "$action" --package-path "$app" --scratch-path "$work/build" --cache-path "$shared/cache" --config-path "$work/config" --security-path "$work/security" --disable-sandbox --jobs 2 "$@" </dev/null
  exit $?
fi
swiftc -parse-as-library "$app/Tests/NativeChecks.swift" "$app/Tests/PreviewChecks.swift" "$app/Tests/DistributionChecks.swift" -o "$work/checks-$tag"
/usr/bin/sandbox-exec -p "$profile" "$work/checks-$tag" "$work" "${1:-harnesses}" </dev/null
