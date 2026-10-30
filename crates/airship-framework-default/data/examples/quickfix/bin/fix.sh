#!/bin/sh
set -eu
check='make test'
"$AIRSHIP_BIN" exec --key agent --access write --prompt-file "$AIRSHIP_UNIT_DIR/prompts/fix.md"
git add -A && git commit -qm "fix: $(basename "$PWD")" || true
if sh -c "$check"; then s=done; else s=failed; fi
printf '{"status":"%s","summary":"%s after fix"}\n' "$s" "$check" > "$AIRSHIP_UNIT_DIR/result.json"
[ "$s" = done ]
