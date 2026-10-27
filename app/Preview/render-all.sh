#!/bin/zsh
# Render every preview screen × light/dark × small/large into a directory, headlessly, in mock mode.
#   Preview/render-all.sh [--no-build] [--screens a,b,…] [--appearances light,dark] [--sizes small,large] [--contrasts normal,high]
#                         [--jobs N] [--delay SECONDS] <out-dir>
# Files are named <screen>-<appearance>-<size>.png. Screens come from the app itself
# (AIRSHIP_PREVIEW_LIST=1); see docs/spec/app.md §18. Mock mode starts no CLI, tmux server or agent.
set -euo pipefail
cd "$(dirname "$0")/.."

build=1 screens= themes= appearances="light,dark" sizes="small,large" jobs=1 delay= contrasts="normal" out=
usage() { print -u2 'usage: render-all.sh [--no-build] [--screens a,b] [--themes all|id,id] [--appearances light,dark] [--sizes small,large] [--contrasts normal,high] [--jobs N] [--delay S] <out-dir>'; exit 2; }
while (( $# )); do
  case "$1" in
    --no-build) build=0; shift ;;
    --themes) [[ $# -ge 2 ]] || usage; themes=$2; shift 2 ;;
    --screens) [[ $# -ge 2 ]] || usage; screens=$2; shift 2 ;;
    --appearances) [[ $# -ge 2 ]] || usage; appearances=$2; shift 2 ;;
    --contrasts) [[ $# -ge 2 ]] || usage; contrasts=$2; shift 2 ;;
    --sizes) [[ $# -ge 2 ]] || usage; sizes=$2; shift 2 ;;
    --jobs) [[ $# -ge 2 ]] || usage; jobs=$2; shift 2 ;;
    --delay) [[ $# -ge 2 ]] || usage; delay=$2; shift 2 ;;
    -*) usage ;;
    *) [[ -z "$out" ]] || usage; out=$1; shift ;;
  esac
done
[[ -n "$out" ]] || usage
[[ "$jobs" =~ '^[1-9][0-9]*$' ]] || { print -u2 "invalid --jobs: $jobs"; exit 2; }
mkdir -p "$out"; out=$(cd "$out" && pwd)

if (( build )); then nice -n 10 swift build -j 4 >/dev/null; fi
bin=${AIRSHIP_PREVIEW_BINARY:-"$(swift build --show-bin-path -j 4)/Airship"}
[[ -x "$bin" ]] || { print -u2 "no binary at $bin"; exit 1; }

# Previews never touch the user's defaults or support files: a throwaway HOME per run.
scratch=$(mktemp -d "${TMPDIR:-/tmp}/airship-render.XXXXXXXX")
trap 'rm -rf "$scratch"' EXIT

if [[ "$themes" == "all" ]]; then
  themes=$(AIRSHIP_MOCK=1 AIRSHIP_PREVIEW=1 AIRSHIP_PREVIEW_LIST=1 HOME="$scratch" CFFIXED_USER_HOME="$scratch" AIRSHIP_HOME="$scratch/.airship" "$bin" </dev/null 2>/dev/null | awk -F '\t' '$1 ~ /^theme-.*-main$/ { sub(/^theme-/, "", $1); sub(/-main$/, "", $1); print $1 }' | paste -sd, -)
fi
if [[ -n "$themes" && -z "$screens" ]]; then screens="main,terminal"; fi
[[ -n "$themes" ]] || themes=default
if [[ -z "$screens" ]]; then
  screens=$(AIRSHIP_MOCK=1 AIRSHIP_PREVIEW=1 AIRSHIP_PREVIEW_LIST=1 HOME="$scratch" CFFIXED_USER_HOME="$scratch" AIRSHIP_HOME="$scratch/.airship" "$bin" </dev/null 2>/dev/null | cut -f1 | paste -sd, -)
fi
[[ -n "$screens" ]] || { print -u2 'no screens listed'; exit 1; }

render_one() {
  local screen=$1 appearance=$2 size=$3 theme=$4 contrast=$5 file="$out/$1-$2-$3.png"
  [[ "$theme" == default ]] || file="$out/$1-$theme-$2-$3.png"
  [[ "$contrast" == normal ]] || file="${file%.png}-$contrast.png"
  if [[ "${AIRSHIP_PREVIEW_RESUME:-0}" == 1 && -s "$file" ]]; then return 0; fi
  local previewHome=$(mktemp -d "$scratch/frame.XXXXXXXX")
  local -a extra=()
  [[ -n "$delay" ]] && extra+=(AIRSHIP_SNAPSHOT_DELAY="$delay")
  [[ "$theme" == default ]] || extra+=(AIRSHIP_THEME="$theme")
  if env AIRSHIP_MOCK=1 AIRSHIP_PREVIEW=1 AIRSHIP_PREVIEW_SCREEN="$screen" AIRSHIP_APPEARANCE="$appearance" AIRSHIP_SIZE="$size" \
       AIRSHIP_PREVIEW_CONTRAST="$contrast" AIRSHIP_SNAPSHOT="$file" HOME="$previewHome" CFFIXED_USER_HOME="$previewHome" AIRSHIP_HOME="$previewHome/.airship" "${extra[@]}" "$bin" </dev/null >/dev/null 2>&1 && [[ -s "$file" ]]; then
    print "rendered $screen $theme $appearance $size $contrast"
  else
    print -u2 "FAILED  $screen $appearance $size"; return 1
  fi
}

failed=0 total=0
typeset -a pids
for contrast in ${(s:,:)contrasts}; do
for theme in ${(s:,:)themes}; do
for screen in ${(s:,:)screens}; do
  for appearance in ${(s:,:)appearances}; do
    for size in ${(s:,:)sizes}; do
      (( ++total ))
      if (( jobs > 1 )); then
        render_one "$screen" "$appearance" "$size" "$theme" "$contrast" &
        pids+=($!)
        if (( ${#pids} >= jobs )); then wait ${pids[1]} || (( ++failed )); pids=(${pids[2,-1]}); fi
      else
        render_one "$screen" "$appearance" "$size" "$theme" "$contrast" || (( ++failed ))
      fi
    done
  done
done
done
done
for pid in $pids; do wait $pid || (( ++failed )); done
print "$((total - failed)) of $total renders in $out"
(( failed == 0 ))
