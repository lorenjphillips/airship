#!/bin/sh
set -eu
set -f

fail() { printf '%s\n' "$*" >&2; exit 1; }
quote() { printf "'%s'" "$(printf '%s' "$1" | sed "s/'/'\\\\''/g")"; }
sha256() {
  if [ -x /usr/bin/sha256sum ]; then
    digest=$(/usr/bin/sha256sum "$1")
  else
    digest=$(/usr/bin/shasum -a 256 "$1")
  fi
  printf '%s\n' "${digest%% *}"
}
ssh_command() {
  "$ssh" -o BatchMode=yes -o ConnectTimeout=10 \
    -o ServerAliveInterval=5 -o ServerAliveCountMax=3 "$@"
}
remote() { ssh_command "$@" </dev/null; }

resolve_home() {
  AIRSHIP_HOME=${1:-"$HOME/.airship"}
  case "$AIRSHIP_HOME" in
    '~') AIRSHIP_HOME=$HOME ;;
    \~/*) AIRSHIP_HOME=$HOME/${AIRSHIP_HOME#\~/} ;;
  esac
  case "$AIRSHIP_HOME" in /*) ;; *) fail 'AIRSHIP_HOME must be absolute.' ;; esac
}

service_manager() {
  system=$(uname -s)
  launchctl=/bin/launchctl
  systemctl=/usr/bin/systemctl
  if [ "$AIRSHIP_TEST_NO_SERVICES" = 1 ]; then
    if [ -n "${DEPLOY_TEST_LAUNCHCTL:-}" ]; then
      launchctl=$DEPLOY_TEST_LAUNCHCTL
      system=Darwin
    elif [ -n "${DEPLOY_TEST_SYSTEMCTL:-}" ]; then
      systemctl=$DEPLOY_TEST_SYSTEMCTL
      system=Linux
    else
      system=Disabled
      skip_restart=1
    fi
  fi
  domain=gui/$(id -u)
  service=$domain/party.airship.service
  plist=$HOME/Library/LaunchAgents/party.airship.service.plist
}

no_service() {
  service_manager
  case "$system" in
    Disabled) return 0 ;;
    Darwin)
      job=0
      "$launchctl" print "$service" >/dev/null 2>&1 || job=$?
      [ "$job" = 113 ] ;;
    Linux)
      state=$("$systemctl" --user show --property=LoadState airship.service 2>/dev/null) || return 1
      [ "$state" = LoadState=not-found ] ;;
    *) return 1 ;;
  esac
}

end_tree() {
  kill -STOP "$1" 2>/dev/null || return 0
  for child in $(ps -A -o pid= -o ppid= | awk -v parent="$1" '$2 == parent {print $1}'); do
    end_tree "$child"
  done
  kill -KILL "$1" 2>/dev/null || :
}

wait_bounded() {
  worker=$1
  (
    sleep "$timeout" &
    clock=$!
    trap 'kill "$clock" 2>/dev/null || :; wait "$clock" || :; exit 0' TERM
    wait "$clock"
    end_tree "$worker"
  ) </dev/null >/dev/null 2>&1 &
  watchdog=$!
  status=0
  wait "$worker" 2>/dev/null || status=$?
  kill "$watchdog" 2>/dev/null || :
  wait "$watchdog" 2>/dev/null || :
  return "$status"
}

show() {
  while IFS= read -r line || [ -n "$line" ]; do
    printf '%s: %s\n' "$host" "$line" >&2
  done
}

check_list() {
  if ! answer=$("$installed" "$@" --json </dev/null 2>/dev/null); then
    printf '%s failed: %s\n' "$*" "$answer" | show
    return 1
  fi
  if ! findings=$(printf '%s\n' "$answer" | LC_ALL=C awk -v kind="$1" "$parser"); then
    printf '%s: invalid %s JSON envelope\n' "$host" "$*" >&2
    return 1
  fi
  if [ -z "$findings" ]; then
    printf '%s: %s clear\n' "$host" "$*" >&2
    return 0
  fi
  if [ "$1" = lane ]; then
    printf 'working lanes (restart ends service-run lanes):\n%s\n' "$findings" | show
    [ "$skip_restart" = 1 ]
  else
    printf '%s:\n%s\n' "$*" "$findings" | show
    listings="$listings $3"
    return 1
  fi
}

preflight() {
  resolve_home "$1"
  host="$2 ($AIRSHIP_HOME)" skip_restart=$3 parser=$4 AIRSHIP_TEST_NO_SERVICES=$5
  printf '%s\n' "$host"
  export AIRSHIP_HOME AIRSHIP_TEST_NO_SERVICES
  unset AIRSHIP_UNIT AIRSHIP_UNIT_ID AIRSHIP_UNIT_DIR AIRSHIP_LAUNCH AIRSHIP_SPEC \
    AIRSHIP_CALLER AIRSHIP_FORWARDED AIRSHIP_ORIGIN_HOST AIRSHIP_DELEGATED AIRSHIP_JSON TMUX TMUX_PANE
  installed=$AIRSHIP_HOME/bin/airship
  if [ ! -f "$installed" ] || [ ! -x "$installed" ]; then
    if error=$(LC_ALL=C ls -d "$installed" 2>&1); then
      fail "$host: installed binary is not executable"
    fi
    case "$error" in
      *': No such file or directory') ;;
      *) fail "$host: cannot examine installed binary" ;;
    esac
    no_service || fail "$host: cannot rule out a registered service"
    printf '%s: first install, nothing in flight\n' "$host" >&2
    printf 'checked\n'
    return 0
  fi
  issues=checked listings=
  check_list move ls --active || issues="checked moves"
  check_list move ls --attention || issues="checked moves"
  check_list lane ls || issues="$issues lanes"
  printf '%s\n' "$issues"
  for flag in $listings; do
    ("$installed" move ls "$flag" </dev/null || printf 'text listing failed\n') 2>&1 | show
  done
}

if [ "${1:-}" = --preflight ]; then
  PATH=/usr/bin:/bin:/usr/sbin:/sbin
  timeout=$7
  preflight "$2" "$3" "$4" "$5" "$6" </dev/null &
  wait_bounded "$!"
  exit 0
fi

if [ "${1:-}" = --digest ]; then
  PATH=/usr/bin:/bin:/usr/sbin:/sbin
  resolve_home "${2:-}"
  [ ! -f "$AIRSHIP_HOME/bin/airship" ] || sha256 "$AIRSHIP_HOME/bin/airship"
  exit 0
fi

observe_job() {
  job=0
  "$launchctl" print "$service" >"$stage/job" 2>/dev/null || job=$?
  current=$(sed -n 's/^[[:space:]]*pid = \([0-9][0-9]*\)$/\1/p' "$stage/job" | sed -n 1p)
  [ "$job" != 113 ] || replaced=1
}

boot_out() {
  if "$launchctl" bootout "$service" 2>"$stage/bootout"; then replaced=1; fi
}

restart_launchd() {
  replaced=
  observe_job
  previous=$current
  "$launchctl" enable "$service"
  unloaded=1
  boot_out
  until "$launchctl" bootstrap "$domain" "$plist" 2>"$stage/launchctl"; do
    observe_job
    if [ -n "$replaced" ] && [ -n "$current" ] && [ "$current" != "$previous" ]; then
      break
    fi
    if [ "$(date +%s)" -ge "$deadline" ]; then
      cat "$stage/bootout" "$stage/launchctl" >&2
      [ -z "$current" ] || fail "The previous service (pid $current) is still running after ${timeout}s."
      fail "Service could not be registered again within ${timeout}s."
    fi
    previous=${current:-$previous}
    [ "$job" != 0 ] || boot_out
    sleep 1
  done
  unloaded=
  observe_job
  while [ -z "$current" ]; do
    [ "$(date +%s)" -lt "$deadline" ] ||
      fail "Service was registered but has no running process after ${timeout}s."
    sleep 1
    observe_job
  done
}

require_service() {
  case "$system" in
    Darwin) [ -f "$plist" ] || fail "Service is not registered: $plist is missing; installed binary left in place." ;;
    Linux) ;;
    *) fail 'Unsupported service manager; installed binary left in place.' ;;
  esac
}

finish_install() {
  if [ -n "$probe" ]; then
    kill "$probe" 2>/dev/null || :
    wait "$probe" 2>/dev/null || :
  fi
  if [ -n "$unloaded" ] && ! "$launchctl" bootstrap "$domain" "$plist" 2>/dev/null; then
    "$launchctl" print "$service" >/dev/null 2>&1 ||
      printf 'Service is left unregistered; run deploy again to register it.\n' >&2 || :
  fi
  rm -rf "$stage"
}

if [ "${1:-}" = --install ]; then
  PATH=/usr/bin:/bin:/usr/sbin:/sbin
  export PATH
  source=$2 expected=$3
  resolve_home "${4:-}"
  skip_restart=$5 timeout=$6
  AIRSHIP_TEST_NO_SERVICES=$7
  export AIRSHIP_HOME AIRSHIP_TEST_NO_SERVICES
  service_manager
  [ ! -f "$source" ] || [ "$(sha256 "$source")" = "$expected" ] || fail 'Uploaded SHA256 mismatch.'
  mkdir -p "$AIRSHIP_HOME/bin"
  stage=$(mktemp -d "$AIRSHIP_HOME/bin/.deploy.XXXXXXXX")
  probe=
  unloaded=
  trap finish_install EXIT
  trap 'exit 1' HUP INT TERM
  binary=$AIRSHIP_HOME/bin/airship
  pending=$binary.restart-pending
  restart=
  result=unchanged
  deadline=$(($(date +%s) + timeout))
  if [ -f "$source" ] && ! cmp -s "$source" "$binary"; then
    cp "$source" "$stage/airship"
    chmod 755 "$stage/airship"
    if [ "$(uname -sm)" = 'Darwin arm64' ]; then
      /usr/bin/codesign --verify --strict "$stage/airship" 2>"$stage/codesign" || {
        cat "$stage/codesign" >&2
        fail 'Staged binary has no valid code signature; installed binary left in place.'
      }
    fi
    result='installed (restart disabled)'
    if [ "$skip_restart" != 1 ]; then
      require_service
      restart=1
      result=installed
    fi
    if [ -f "$binary" ]; then
      cp -p "$binary" "$stage/airship.prev"
      mv -f "$stage/airship.prev" "$binary.prev"
    fi
    : >"$pending"
    mv -f "$stage/airship" "$binary"
  elif [ "$skip_restart" = 1 ]; then
    [ ! -f "$pending" ] || result='unchanged (restart still pending)'
  elif [ -f "$pending" ]; then
    require_service
    restart=1
    result='unchanged (service restarted)'
  elif [ "$system" = Darwin ] && [ -f "$plist" ] &&
    ! "$launchctl" print "$service" >/dev/null 2>&1; then
    : >"$pending"
    restart=1
    result='unchanged (service registered again)'
  fi
  if [ -n "$restart" ]; then
    if [ "$system" = Darwin ]; then
      restart_launchd
    else
      "$systemctl" --user restart airship.service
    fi
    rm -f "$pending"
  fi
  [ "$(sha256 "$binary")" = "$expected" ] || fail 'Installed SHA256 mismatch.'
  while [ "$(date +%s)" -lt "$deadline" ]; do
    "$binary" service status --json >"$stage/status" 2>&1 </dev/null &
    probe=$!
    while kill -0 "$probe" 2>/dev/null; do
      [ "$(date +%s)" -lt "$deadline" ] || break
      sleep 1
    done
    [ "$(date +%s)" -lt "$deadline" ] || break
    if wait "$probe" && grep -Eq '"ready"[[:space:]]*:[[:space:]]*true[[:space:]]*[,}]' "$stage/status"; then
      probe=
      printf '%s; sha256=%s; ready\n' "$result" "$expected"
      exit 0
    fi
    probe=
    sleep 1
  done
  cat "$stage/status" >&2
  fail "Service not ready within ${timeout}s ($result; SHA256 verified)."
fi

timeout=${DEPLOY_TIMEOUT:-30}
case "$timeout" in ''|*[!0-9]*|0*) fail 'DEPLOY_TIMEOUT must be positive seconds without leading zeros.' ;; esac
skip_restart=${DEPLOY_SKIP_RESTART:-0}
no_services=${AIRSHIP_TEST_NO_SERVICES:-0}
for host in ${DEPLOY_HOSTS:-}; do
  case "$host" in -*) fail "Invalid SSH destination: $host" ;; esac
done
cd "$(dirname "$0")/.."
script=$PWD/scripts/deploy.sh
binary=${CARGO_TARGET_DIR:-target}/fast/airship
parser=$(cat scripts/deploy-list.awk)
ssh=/usr/bin/ssh
if [ "$no_services" = 1 ]; then ssh=${DEPLOY_TEST_SSH:-$ssh}; fi
refused=0
review() {
  case "$1" in
    checked) return ;;
    "checked moves"|"checked lanes"|"checked moves lanes") ;;
    *) printf '%s: preflight failed, moves and lanes unchecked\n' "$host" >&2; set -- "unchecked moves lanes" ;;
  esac
  case "$1" in
    *moves*) override DEPLOY_ALLOW_MOVES "${DEPLOY_ALLOW_MOVES:-0}" ;;
  esac
  case "$1" in
    *lanes*) override DEPLOY_ALLOW_WORKING_LANES "${DEPLOY_ALLOW_WORKING_LANES:-0}" ;;
  esac
}
override() {
  if [ "$2" = 1 ]; then
    printf '%s: continuing with %s=1\n' "$host" "$1" >&2
  else
    printf '%s: set %s=1 to override\n' "$host" "$1" >&2
    refused=1
  fi
}
check_host() {
  host="$1 (${AIRSHIP_HOME:-~/.airship})"
  status=0
  if [ "$2" = local ]; then
    result=$(/bin/sh "$script" --preflight "${AIRSHIP_HOME:-}" "$1" "$skip_restart" "$parser" "$no_services" "$timeout") || status=$?
  else
    result=$(
      ssh_command "$1" "/bin/sh -s -- --preflight $(quote "${AIRSHIP_HOME:-}") $(quote "$1") $(quote "$skip_restart") $(quote "$parser") $(quote "$no_services") $timeout" <"$script" &
      wait_bounded "$!"
    ) || status=$?
  fi
  newline='
'
  case "$result" in
    *"$newline"*) host=${result%%"$newline"*} result=${result#*"$newline"} ;;
    *) [ -z "$result" ] || host=$result; result=failed ;;
  esac
  case "$status:$result" in
    0:*) ;;
    137:"checked moves"*) printf '%s: text listing timed out\n' "$host" >&2 ;;
    *) result=failed ;;
  esac
  review "$result"
}
check_host local local
for destination in ${DEPLOY_HOSTS:-}; do
  check_host "$destination" remote
done
[ "$refused" = 0 ] || fail 'Deploy refused by preflight.'
if [ "${DEPLOY_DRY_RUN:-0}" = 1 ]; then
  printf 'Preflight passed, deploy would proceed.\n' >&2
  printf '%s build --locked --profile fast -p airship --bin airship\n' "${CARGO:-cargo}"
  for host in local ${DEPLOY_HOSTS:-}; do
    printf '%s: dry run; copy %s (SSH/SCP for remotes) beside %s/bin/airship; if changed, /usr/bin/codesign --verify --strict the staged copy (macOS arm64), save airship.prev and atomic mv; restart unless disabled (skip=%s, no-services=%s): require ~/Library/LaunchAgents/party.airship.service.plist before the mv, then /bin/launchctl enable and /bin/launchctl bootout gui/<uid>/party.airship.service, bootstrap gui/<uid> with that plist, which also starts it (macOS; a job loaded meanwhile with a new pid counts as registered once bootout succeeded or the job was seen absent; a fresh registration drops the launch constraint pinned to the previous binary; an exit in between attempts bootstrap once more, and an unchanged binary whose job is not loaded is registered again) or /usr/bin/systemctl --user restart airship.service (Linux); airship.restart-pending is kept beside the binary from before the mv, also when the restart is disabled, until the new process is registered, and while it exists an unchanged binary is restarted, even if the service was restarted by hand; verify SHA256 and service status --json ready within %ss\n' \
      "$host" "$binary" "${AIRSHIP_HOME:-~/.airship}" "$skip_restart" "$no_services" "$timeout"
  done
  exit 0
fi
"${CARGO:-cargo}" build --locked --profile fast -p airship --bin airship </dev/null
expected=$(sha256 "$binary")
logs=$(mktemp -d "${TMPDIR:-/tmp}/airship-deploy.XXXXXXXX")
trap 'rm -rf "$logs"' EXIT
trap 'exit 1' HUP INT TERM

deploy_remote() (
  host=$1
  stage=$(remote "$host" /usr/bin/mktemp -d /tmp/airship-deploy.XXXXXXXX)
  trap 'remote "$host" "/bin/rm -rf $(quote "$stage")" || :' EXIT
  trap 'exit 1' HUP INT TERM
  /usr/bin/scp -q -o BatchMode=yes -o ConnectTimeout=10 \
    -o ServerAliveInterval=5 -o ServerAliveCountMax=3 \
    "$script" "$host:$stage/" </dev/null
  if [ "$(remote "$host" "/bin/sh $(quote "$stage/deploy.sh") --digest $(quote "${AIRSHIP_HOME:-}")")" != "$expected" ]; then
    gzip -6 -c "$binary" | /usr/bin/ssh -o BatchMode=yes -o ConnectTimeout=10 \
      -o ServerAliveInterval=5 -o ServerAliveCountMax=3 "$host" "gzip -dc > $(quote "$stage/airship")"
  fi
  remote "$host" "/bin/sh $(quote "$stage/deploy.sh") --install $(quote "$stage/airship") $(quote "$expected") $(quote "${AIRSHIP_HOME:-}") $(quote "$skip_restart") $(quote "$timeout") $(quote "$no_services")"
)

/bin/sh "$script" --install "$binary" "$expected" "${AIRSHIP_HOME:-}" \
  "$skip_restart" "$timeout" "$no_services" >"$logs/0" 2>&1 &
set -- "local:$!"
index=0
for host in ${DEPLOY_HOSTS:-}; do
  index=$((index + 1))
  deploy_remote "$host" >"$logs/$index" 2>&1 &
  set -- "$@" "$host:$!"
done
index=0
failed=0
for job do
  host=${job%:*}
  if wait "${job##*:}"; then
    printf '%s: OK %s\n' "$host" "$(cat "$logs/$index")"
  else
    printf '%s: FAILED\n' "$host" >&2
    cat "$logs/$index" >&2
    failed=1
  fi
  index=$((index + 1))
done
exit "$failed"
