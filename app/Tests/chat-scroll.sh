#!/bin/sh
set -eu
exec </dev/null
cd "$(dirname "$0")/../Sources/Airship"
work=$(mktemp -d "${TMPDIR:-/tmp}/chat-scroll.XXXXXXXX")
work=$(cd "$work" && pwd -P)
trap 'rm -rf "${work:?}"' EXIT
mkdir -p "$work/home" "$work/tmp" "$work/airship"
export HOME="$work/home" CFFIXED_USER_HOME="$work/home" TMPDIR="$work/tmp/" AIRSHIP_HOME="$work/airship"
export AIRSHIP_TEST_NO_SERVICES=1 CLANG_MODULE_CACHE_PATH="$work/cache"
sed '/^@MainActor extension ChatSession/,$d' ChatPaging.swift > "$work/Scroll.swift"
sed -n '/^struct TermTarget:/,/^}/p' TerminalPane.swift > "$work/Target.swift"
sed -n '/^enum Activity:/,/^    var color: Color {/p' Activity.swift | sed '$d' > "$work/Activity.swift"
echo '}' >> "$work/Activity.swift"
swiftc -swift-version 5 -parse-as-library -target "$(uname -m)-apple-macosx15.0" \
    Model.swift ConversationBinding.swift CLI.swift Feed.swift CLIInstall.swift Transcript.swift Markdown.swift ChatHistory.swift \
    "$work/Activity.swift" "$work/Target.swift" "$work/Scroll.swift" ../../Tests/ChatScrollHarness.swift -o "$work/check"
"$work/check"
