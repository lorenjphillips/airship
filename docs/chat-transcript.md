# Chat transcript retention and layout (issue 41)

The transcript uses the remaining height in the chat's vertical stack. Its composer is a sibling, not a safe-area inset that participates in measuring the scroll content. The outer viewport reports height only when its size changes; it does not propose list sizes through a GeometryReader. Scroll targets, initial bottom alignment, explicit find anchors and visibility tracking remain in place. Earlier paging restores the visible row after prepending and evicting distant rows.

Retain at most 500 displayed events (400 plus 100 rows of slack) and 400 deferred live events per conversation. Live overflow trims from the front; earlier paging trims from the back. A usable server page token is preferred. When none aligns with the bounded window, recover an older page with `transcript --around <first-retained-event>`; never manufacture an opaque cursor or keep growing while waiting for one. Expanded IDs, spacing and paging anchors are pruned with the retained rows. A page larger than the window also needs event-anchor recovery.

If backward paging or deferred-event overflow drops a part of the live tail, automatic follow stays in browsing mode. Jump to latest restarts the follower with a fresh tail page. This avoids displaying disconnected history as one continuous range. The existing eight-conversation / 3,200-row / 16 MiB inactive-cache eviction policy remains in effect. Individual full messages can still be large; these limits bound retained event counts rather than promise a fixed process RSS.

PR #43 resolution: Return to latest clears browsing before reopening both search context and an evicted live tail. A search hit may belong to the current session, so session equality cannot distinguish its retained older page from a fresh tail; leaving browsing enabled would defer the replacement page and keep `needsLatest` set. Both paths share the reset and reopen operation. The session-level recovery harness exercises current-session search, six backward pages that evict the tail, and Return to latest for both synthetic runtimes; it also covers the same eviction without search context. It requires the fresh tail to replace retained older rows with no deferred events, browsing state or latest-page requirement left behind.

Spacing is cached in unscaled points when row membership or kinds change. Text-only streaming updates preserve both row identities and the spacing cache; zoom applies at rendering time. Find indexes matching event IDs when results change, so the history-hit fallback does not rescan transcript text in the view body.

Audit: Finder had intrinsic vertical sizing around its lazy scroll view; it now uses its configured viewport height. Compact conversation search now also has an explicit viewport. CommandPalette and SlashPopup already have explicit list heights, so their scroll layouts need no change.

Release packaging adds compiler debug information and emits `Airship.app.dSYM` (or the configured app name) beside the staged app, outside the bundle. No installed app or GUI was used for validation. This host's SDK is 15.5, below the packaging requirement of 26, so packaged dSYM generation cannot be exercised here.

Validation:

- `AIRSHIP_TEST_NO_SERVICES=1 RUST_TEST_THREADS=2 make check` passed, including lint, formatting, Clippy, workspace tests, boundary checks, generated docs and scrub. The first default-concurrency run failed the existing routed-watcher timing assertion at 921 ms; the complete reduced-concurrency rerun passed.
- `AIRSHIP_TEST_NO_SERVICES=1 make check-app` passed all native harnesses. A final focused transcript harness also passed after adding overlap recovery coverage.
- Regression coverage includes 5,000 live appends, 50 older pages, deferred-event and single-batch overflow, insufficient known cursor boundaries, metadata eviction, overlapping around pages, fresh-tail reconciliation, stable row identities and spacing invalidation only on kind changes.
- The 5,000-event fixture prepared 400 rows in 2.69 ms; 100 appends took 8.92 ms in one run. These are model/preparation timings, not a GUI layout benchmark.
- The isolated SwiftPM app build passed using disposable homes, private caches and the native check sandbox. Build-script syntax and diff whitespace checks passed. Release packaging remains untested because this host lacks SDK 26.

Visual confirmation and symbolication of a future hang remain release-host checks; no GUI tests ran on this contributor machine.

PR #43 resolution validation:

- `AIRSHIP_TEST_NO_SERVICES=1 make check-app` passed.
- `AIRSHIP_TEST_NO_SERVICES=1 app/Tests/check.sh full` passed, including 116 transcript recovery checks and 690 conversation lifecycle checks, using disposable homes and synthetic transcript processes without GUI tests.
- The first repository check exceeded the existing ChatSession line-count ratchet; the shared branch now reduces the file by one line. A subsequent two-thread run timed out in `first_prompt_titles_a_thread_before_its_session_binds` waiting for synthetic idle state. Both title tests passed alone with one test thread; `AIRSHIP_TEST_NO_SERVICES=1 RUST_TEST_THREADS=1 make check` then passed in full, including scrub. Final `make lint` and `git diff --check` passed.
