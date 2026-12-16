# Chat transcript retention and layout (issue 41)

The transcript uses the remaining height in the chat's vertical stack. Its composer is a sibling, not a safe-area inset that participates in measuring the scroll content. The outer viewport reports height only when its size changes; it does not propose list sizes through a GeometryReader. Scroll targets, initial bottom alignment, explicit find anchors and visibility tracking remain in place. Earlier paging restores the visible row after prepending and evicting distant rows.

Retain at most 500 displayed events (400 plus 100 rows of slack) and up to 400 deferred live events totaling at most 4 MiB per conversation. Live overflow trims from the front; earlier paging trims from the back. A usable server page token is preferred. When none aligns with the bounded window, recover an older page with `transcript --around <first-retained-event>`; never manufacture an opaque cursor or keep growing while waiting for one. Expanded IDs, spacing and paging anchors are pruned with the retained rows. A page larger than the window also needs event-anchor recovery.

If backward paging or deferred-event overflow drops a part of the live tail, automatic follow stays in browsing mode. Jump to latest restarts the follower with a fresh tail page. This avoids displaying disconnected history as one continuous range.

## Retained payload budgets

Count UTF-8 bytes for event strings, including tool metadata, result text, diffs and attachment metadata. An attachment contributes only its descriptor. Charge parsed Markdown strings and split diff lines separately from their source, even if Swift shares storage. These measurements exclude collection overhead, navigation state and transient parsing allocations. They do not predict process RSS.

- Deferred events use one quarter of the inactive budget so one browsing thread cannot fill the cache with pending traffic alone. Charge prepared Markdown alongside its deferred event. A replacement changes the charge for its ID. Drop the oldest events until both limits hold. Even a single oversized event sets the fresh-tail requirement. Displayed messages stay complete.
- Inactive histories share 16 MiB across eight conversations and 3,200 displayed rows. Cache the payload cost of each displayed row on creation and update. At deactivation, add those costs to the launch prompt and deferred events, stopping once the history exceeds 16 MiB. Restore the destination before admitting the outgoing history. Skip a history that cannot fit alone, otherwise evict the least recently used histories until all limits hold.
- The transcript reader prepares Markdown for the last 400 events of each incoming page. Each event carries its immutable document through the existing bounded delivery queue. Equal text within the page shares one parse. A new or updated row adopts the document directly, and changing the event text invalidates its preparation. The preparation stays local to the client and is omitted from encoded events.
- The shared cache reuses documents across pages. It holds up to 400 entries and 4 MiB combined for source keys and parsed text. Oversized entries bypass the cache. Eviction follows insertion order and leaves in-flight events intact. A discarded page releases its own references without a separate pending registry.

### Synthetic measurements

With `AIRSHIP_TEST_NO_SERVICES=1 app/Tests/check.sh transcript` and closed stdin, the harness measured the following retained payloads.

| Case | Before | After |
| --- | ---: | ---: |
| A 9 MiB displayed tool and 3 MiB deferred tool share the cache with an older 4 MiB history. Adding 1 MiB evicts the older history. | 16,777,216 B | 13,631,488 B |
| Two 1 MiB plain paragraphs fill the preparation cache including parsed text. Adding `é` evicts the first paragraph. | 4,194,304 B | 2,097,156 B |

The harness checks document identity after another page with overlapping event IDs evicts a 1 MiB paragraph. It also checks a 2 MiB plus one byte paragraph whose combined charge exceeds 4 MiB, repeated text during eviction, and delivery through browsing and follow.

A 17 MiB tool event remained complete while active and bypassed inactive retention without evicting other histories. Growing a pending tool from 1 to 3 MiB alongside a 2 MiB event evicted the older event, preserved the earlier cursor and required a fresh page. Reconciliation restored a full 5 MiB event and cleared the deferred charge.

## Paging and layout validation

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

## First-page transport recovery (issue 138)

Chat starts its 30-second first-page deadline when it launches the CLI. The CLI connects to the service before starting its own response timeout. If chat times out first or the CLI fails to launch, the follower must report the failure and end in the same batch. Ending releases the session's follower reference so a host reconnect or the existing bounded retry can start a fresh tail read. Manual Retry remains available. No message is replayed.

For a visible live unit, automatic retries wait 0.4, 2, 6 and 15 seconds. Count the 20-second stability interval from the first accepted page. Counting time spent waiting for that page would renew the budget after every 30-second timeout. An explicit reopen or a new conversation starts a fresh budget. Record loss still requires explicit recovery.
