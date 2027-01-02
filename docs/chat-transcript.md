# Chat transcript retention and layout (issue 41)

The transcript uses the remaining height in the chat's vertical stack. Its composer is a sibling outside the scroll content. Background geometry readers measure the space already assigned by layout. Earlier paging restores the visible row after prepending and evicting distant rows unless the reader has moved on.

Retain at most 500 displayed events (400 plus 100 rows of slack) and up to 400 deferred live events totaling at most 4 MiB per conversation. Live overflow trims from the front; earlier paging trims from the back. A usable server page token is preferred. When none aligns with the bounded window, recover an older page with `transcript --around <first-retained-event>`; never manufacture an opaque cursor or keep growing while waiting for one. Expanded IDs, spacing and paging anchors are pruned with the retained rows. A page larger than the window also needs event-anchor recovery.

If backward paging or deferred-event overflow drops a part of the live tail, automatic follow stays in browsing mode. Jump to latest restarts the follower with a fresh tail page. This avoids displaying disconnected history as one continuous range.

On a same-session reconnect while browsing (issue 150), the incoming tail must start with a nonempty, ordered suffix of the displayed and deferred event IDs combined. A match can lie entirely in deferred rows. Without that overlap, preserve the viewport and earlier cursor and require Jump to latest to reload. The replacement page supplies its own earlier cursor so paging can reach turns missed while disconnected.

While following live or returning to latest (issue 154), a successful tail with an explicit empty event list replaces the retained history even when the session ID stays the same. Discard deferred rows and the old paging cursor before accepting new turns. Unavailable pages, missing event lists and empty poll updates leave the history intact.

## Two sends during a working turn (issue 552)

A delivery can replace the pending input, advance the transcript and shrink the queue in the same layout update. Observe the projected inputs, interrupt notice, transcript revision and available scroll viewport together in the background of the scroll view. The background reads the space assigned by the parent. It never proposes a size for the transcript. Keep the pending input's local ID until the matching native event is confirmed. Resolve the last row at scroll time so a queued scroll uses the current target even if delivery has replaced that row.

An estimated height change alone never starts a follow. Remember the history epoch and last event ID only when a row is visible and the transcript reaches the bottom. A new tail starts with a scroll to the last displayed row. If the lazy stack leaves a gap above the bottom padding, aim subsequent corrections at the transcript. Repeating the same row scroll can leave the newest reply out of view indefinitely. If a revision interrupts an append before it lands, the replacement attempt still starts at the row.

An in-place edit in the same epoch and viewport only needs a transcript scroll if there is a gap. Stop correcting a continuing follow once pinned. Each attempt has a fixed budget of 30 ticks. Blank landings detour through other rows and return to a row before correcting any remaining gap. User interaction and row jumps clear the remembered position.

A Find jump used to keep scrolling to its old row when delivery changed the estimated height after Find closed. Corrections now belong to the active match and query. A jump can land on a different row even when the transcript looks populated. Use the visible IDs to check for the requested row, resolving folded calls through the session. A miss uses the existing detour budget. A match at the start of a message keeps the row's top anchor. Later hits and tool details can reveal individual lines. If Find closes during a detour, return from the detour before retiring the jump.

The headless layout harness sends two messages to a synthetic working agent over a 400-row history. It reverses the order of the queue receipt and native event and repeats the sequence while reading an earlier reply. After the last signal, allow at most eight run-loop turns with work and require the final eight samples to stay quiet. The counters cover app callbacks and scroll requests. They do not measure internal SwiftUI placement passes.

Both systems reproduced scrolling after Find closed. Neither reproduced a sustained main-thread hang. These are observations after the second confirmation in one run per build. Geometry counts scroll geometry actions, size counts viewport size changes and writes count changes to the outer viewport height.

| macOS | Position | Build | Follow calls | Scroll requests | Geometry | Size | Writes | Busy turns |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 26.7.4 | Following | Before | 2 | 2 | 5 | 1 | 0 | 3 |
| 26.7.4 | Following | After | 1 | 1 | 3 | 1 | 0 | 3 |
| 26.7.4 | Browsing | Before | 0 | 2 | 1 | 0 | 0 | 2 |
| 26.7.4 | Browsing | After | 0 | 0 | 1 | 0 | 0 | 1 |
| 27.2.1 | Following | Before | 2 | 1 | 1 | 1 | 0 | 2 |
| 27.2.1 | Following | After | 1 | 1 | 1 | 1 | 0 | 2 |
| 27.2.1 | Browsing | Before | 0 | 2 | 1 | 0 | 0 | 2 |
| 27.2.1 | Browsing | After | 0 | 0 | 1 | 0 | 0 | 1 |

Across both sends including the final confirmation while browsing, scroll requests fell from nine to zero on macOS 26.7.4 and from eight to zero on macOS 27.2.1. The builds used SDKs 27.3 and 15.5 respectively.

### Sustained revisions (issue 552)

The production window holds at most 500 rows. Only the staged layout harness lifts the limit to exercise larger histories. It checks the loaded count, a single projected pending input, follow mode, visible rows and the bottom gap on every revision. Short replies, long wrapped replies and tool rows share the stack. The last reply cycles through five lengths. Each text update is followed by a timestamp-only revision with the same text.

The harness drives six run-loop turns per revision, advancing the 16 ms correction wait explicitly each turn. It drains another 36 turns after the stream. A SwiftUI `Layout` around each event and pending row counts calls to `placeSubviews`. This measures row placement work exposed to the app. Private stack passes, anchor translations and prefetch calls are outside that count. Main-thread CPU time covers applying the revision and driving layout. It excludes initial loading and is observational only.

Each row summarizes 200 revisions. Parentheses give the maximum for one revision. Stationary counts requests across the 100 timestamp-only revisions. The regression allows one request per revision, zero stationary or drain requests and at most 40 row placements per revision at every history size. All six runs after the follow changes stayed pinned, with 80 requests and 240 placements each. These timings predate the change to visibility measurement below.

| macOS | Events | Build | Requests/revision (max) | Stationary | Placements/revision (max) | CPU ms/revision |
| --- | ---: | --- | ---: | ---: | ---: | ---: |
| 26.7.4 | 200 | Before | 2.00 (2) | 200 | 1.40 (4) | 4.079 |
| 26.7.4 | 200 | After | 0.40 (1) | 0 | 1.20 (4) | 2.659 |
| 26.7.4 | 2,000 | Before | 1.00 (1) | 100 | 1.20 (4) | 5.497 |
| 26.7.4 | 2,000 | After | 0.40 (1) | 0 | 1.20 (4) | 2.653 |
| 26.7.4 | 8,000 | Before | 1.00 (1) | 100 | 1.70 (5) | 9.914 |
| 26.7.4 | 8,000 | After | 0.40 (1) | 0 | 1.20 (4) | 3.077 |
| 27.2.1 | 200 | Before | 1.00 (1) | 100 | 1.60 (6) | 8.547 |
| 27.2.1 | 200 | After | 0.40 (1) | 0 | 1.20 (4) | 8.175 |
| 27.2.1 | 2,000 | Before | 1.00 (1) | 100 | 1.60 (6) | 9.287 |
| 27.2.1 | 2,000 | After | 0.40 (1) | 0 | 1.20 (4) | 5.958 |
| 27.2.1 | 8,000 | Before | 1.00 (1) | 100 | 1.60 (6) | 10.047 |
| 27.2.1 | 8,000 | After | 0.40 (1) | 0 | 1.20 (4) | 6.512 |

The pre-PR code repeated scrolls and spent more CPU time per revision as history grew in the runs above. The effect varied. The macOS 26 baseline and an earlier macOS 27 baseline wrapped rows directly in the placement probe. The shared harness enables it only during streaming. The earlier macOS 27 baseline made 538, 544 and 200 requests respectively, peaking at three per revision, with CPU times of 13.826, 13.543 and 11.273 ms. This confirms redundant work. Neither system showed an unbounded correction loop, and larger histories did not consistently multiply requests. These measurements cannot establish the cause of the sustained hang in issue 552.

### Multiple layout updates in one frame (issue 552)

Four samples across two incidents showed repeated lazy placement and `LazyLayoutCacheItem.AllItemsPhaseMutation` within `GraphHost.flushTransactions()`. The earlier incident had two `ScrollTargetVisibilityChange` faults and one `OnScrollGeometryChange` fault. App scroll counts cannot detect a loop that stays inside the framework.

The headless harness reads `OSLogStore` for its own process after unmounting Chat. It fails on any multiple-update-per-frame diagnostic, including ones from other modifiers, and requires its own completion marker. A separate control that changed row height from a geometry callback produced the geometry diagnostic on macOS 27.2.1.

On macOS 26.7.4 the first sweep used a working mock unit and real AppKit message views. Each variant sent twice while following, then twice while reading an earlier reply. Receipts and events arrived in opposite orders. The full window started at 500 rows. Live delivery trimmed the front while appending at the back. While reading, Chat deferred new events until Jump to latest. Counts below describe one run. The exact frame varied between runs.

| Change from the 400-row mixed history | Faults observed |
| --- | --- |
| Initial load, height changes, Find and paging | 2 visibility, 1 geometry across this group |
| Switch back from tables and prepare the live history | 1 geometry |
| Two sends | 2 visibility during the final browsing and return-to-latest interval |
| Full window, unanimated 320-point width changes, or a tool disclosure | None in each case |
| Width changes with the sidebar's `Motion.panel` | 1 revision observer `onChange` while following the first pending send |
| Toggle the ended-terminal flag, then separately put `.animation(Motion.fast, value:)` above Chat | None in either case. The production modifier is on the separate Terminal branch. |
| Animate the mutations, with and without front trimming | None in either case |
| Replace tool rows with wrapped AppKit replies | None |
| Lay out each mutation synchronously, with and without trimming, then combine trimming, disclosure and both animations | None in these three cases |
| Randomized history replacements | 2 visibility, 1 geometry |

Clearing animation on the scroll view alone still produced the incident's pair of visibility faults and one geometry fault at a 460-point window height and again with the first send pending. The animated width case still logged a revision observer fault. With two sends outstanding together, the first inline input moved into a two-entry queue. Neither short nor multiline messages logged a fault in that trial, including the combined resize and disclosure case.

The stack supplies bounds anchors for placed events, folded tool runs, notices and pending inputs. One background measurement intersects them with the scroll viewport. A visible fraction of 0.01 selects the first reading anchor. The same pass collects all row IDs visible by at least 0.000001 so a small slice of a tall message still counts for blank recovery. The scroller checks those IDs against the session's current folds. When a gesture reaches the top, paging waits for a top measurement with a readable row, even if the gesture has already ended. Chat saves that row as the anchor before requesting earlier messages. This replaces both target observers and the scroll geometry observer.

Using `.task(id:)` for each extent still logged four `onChange` faults on each of macOS 26.7.4 and 27.2.1. Each background reader now passes values to a zero-size AppKit view. Its coordinator keeps one pending value and schedules at most one main-actor task to consume the latest layout. Dismantling the view discards pending work. The separate viewport and revision measurement uses the same mechanism so intermediate layouts cannot synchronously change the queue, Find results or browsing state.

The first run with coalesced measurements logged no faults on macOS 26.7.4, but two samples during the first send showed no event row. Targeting the last row on every revision caused 100 stationary scrolls over the 200-event fixture on macOS 27.2.1. The follow task therefore distinguishes a new tail from an in-place edit. Both cases keep the same correction budget.

To repeat the regression, run `sh app/Tests/check.sh chat-layout`. It grows the last reply, resizes the 900-point-wide window from 760 to 460 points tall, then exercises paging and session switches. At 520 points tall it sends twice over the mixed history, first while pinned and then while reading row 150. Each send adds a tool and a two-line reply while the input is pending, expands the reply to eleven lines, and replaces the input with the confirmed user event. Before the third pair, the harness fills the 500-row window. It animates a 320-point sidebar inset during insertion and confirmation. Paging must now restore the measured anchor without the harness assigning it.

Before tool folding, both runs logged zero per-frame faults, including at the 460-point resize and the first pending send. All 164 changes settled. The 91 jumps showed rows within 203 ms on macOS 26.7.4 and 111 ms on macOS 27.2.1. Each system stayed pinned through 600 revisions, with at most one scroll per revision and zero stationary or drain requests. Neither scrolled during delivery while browsing. The sustained hang itself did not reproduce. The regression covers its observed precursor.

### One last reply (issue 552)

Editing a streaming reply in place and sending twice can both miss an append that stops short. The next change can start a new follow and hide the gap. The harness now pins a mixed history ending in a 90-line reply and a tool call, appends a single short or wrapped reply, and sends nothing else. It advances 36 turns to drain the correction budget. For eight more turns it requires visible rows, follow mode and a bottom gap of at most 13 points, including the 12 points of padding.

With seed 99, the isolated case on the previous PR head (`3ca1c254`, macOS 27.2.1) left nine replies 358–634 points short. One additional load missed its starting position. Both reply lengths failed in both history sizes. The final harness also separates tool calls with replies in half the histories so the stack still has exactly 120 or 400 rows after tool folding.

During two sends, successive scrolls to a pending input could leave zero event rows mounted while the preceding reply grew or the input disappeared. Each displayed row now keeps its own container in the lazy stack, including when a new row takes its place at the end. The last container also holds any pending inputs. The row and each input retain separate measurement anchors. With an empty history, a starting prompt or an intervening notice, the inputs keep their own position at the end. Grouping several recent events together disrupted Find and folding, so earlier rows stay independent.

On macOS 26.7.4 and 27.2.1 all 16 quiet appends stayed within 12 points of the bottom. Both systems settled all 164 changes and passed 110 jumps, including folded runs. Neither logged a multiple-update-per-frame fault. Across 600 streaming revisions per system each revision requested at most one scroll, with none on stationary updates or after the stream. A separate run on macOS 26 repeated the two sends 15 times without a blank sample. The sustained hang in issue 552 remains unconfirmed.

## Paging, full messages and disclosures (UI38–UI40)

Jump to latest and scrolling back to the live tail retire the outstanding earlier-page request. Its response can no longer change the visible rows, cursor, failure or loading state, even if the user starts another page read. A successful prepend restores the prior visible anchor using the existing bounded scroll recovery. A new gesture, scrolling away from the top during the same gesture, a newer jump such as Find, or leaving the view cancels that restoration. A page that is still valid can load without scrolling back.

On `dada3219`, `ChatScrollHarness` paged with row 120 still measured when the gesture ended at the top. It now requires the page to wait for row 0. `ChatLayoutHarness` suspends a page at row 60, jumps to row 30 with Find and releases the response. The earlier rows must load without another scroll request.

Load full message accepts either a single event or a page. Only the requested ID can update the original row. A stream edit, eviction or history replacement while the read is pending invalidates it. Other rows and the pending count stay intact.

A disclosure pauses follow for 350 ms in its own history. Toggling again restarts that interval. Rebuilding the scroll view, restoring another history, leaving the pane or jumping to latest cancels the pause. Only the current history can enter browse mode when the interval ends.

## Mac harness timing (issue 538)

### Fixture startup under compiler load

Three headless runs of `make check-app` on an M1 overlapped successive `cargo build --profile fast -p airship` builds in fresh target directories with four Rust jobs. Stdin was closed and `AIRSHIP_TEST_NO_SERVICES=1` was set. Temporary timestamps measured from the call to start the fixture to its first matching callback on the main actor.

| Baseline run | Feed resync | Host frame | Transcript event | Outcome |
| --- | ---: | ---: | ---: | --- |
| 1 | 8.75 ms | 9.71 ms | 155.66 ms | Blank limit on load and earlier paging, tall reply position and first hit |
| 2 | 28.25 ms | 20.10 ms | 127.83 ms | Tall reply position |
| 3 | 12.43 ms | 11.42 ms | 141.75 ms | Passed |

All three baseline runs met the old startup deadlines of 500, 1,000 and 1,500 ms. The failures in this sample were in chat layout. These measurements do not establish how often fixture startup exceeds a short deadline under load.

`ProtocolHarness` and `TranscriptHarness` now wait for callbacks or fixture writes with a 15 s deadline for missing events. A standalone check received a delayed signal after 2.08 s and another retained a signal sent before the wait. The feed restart check still requires less than one second from the start of the refresh burst on a ready fixture to the restart callback. The follower shutdown check still requires less than 0.2 s of CPU in a half-second idle sample.

Five subsequent runs under compiler load recorded these startup times with event waits. Those runs also used experimental scroll logic, a different tall reply fixture and a different blank-time measurement. Only the fixture timings are comparable here.

| Run | Feed resync | Host frame | Transcript event |
| --- | ---: | ---: | ---: |
| 1 | 9.62 ms | 11.47 ms | 136.86 ms |
| 2 | 7.38 ms | 7.10 ms | 156.27 ms |
| 3 | 5.79 ms | 8.90 ms | 149.98 ms |
| 4 | 9.24 ms | 9.47 ms | 150.00 ms |
| 5 | 5.41 ms | 9.83 ms | 142.09 ms |

### Fixture readiness and visible results (issue 538)

The cancellation check waits for the child to record its operation ID and signal acceptance before starting the two-second cancellation clock. The host isolation timer starts when a stalled read has launched. The healthy command's one-second limit and the 0.7 s and 1.6 s cold launch limits include process startup. The preparation heartbeat still has two seconds once preparation begins.

The lifecycle, recovery and feed fixtures have 15 s to start. When a callback is unavailable they poll every 5 ms. On an established feed, detecting a stop has three seconds and automatic recovery has eight. The sign-in harness sets the model’s pause to one second and holds the refresh until success appears. It then requires the refreshed email during that success state and checks the return to idle separately.

Recovery and lifecycle checks allow four seconds for every recorded child PID to disappear. After a damaged frame or a reset that requires a new follower, including a later change of ownership, the fixture waits for the client to close its input. It records a failure after four seconds and allows one more second before returning. The ordinary 25-second expiry also records a failure. The harness checks these records even if every child has already exited, including followers started under a legacy name.

A separate timer ends a switch even if the display link never fires. The rendering harness measures page application and first paint separately from activation. Fixture readiness has 15 seconds. First paint, including follower launch, must take less than 100 ms locally and less than three seconds for the delayed remote page. The remote hint must appear in 150–300 ms and full-page framing has 150 ms from launch.

The follower check measures from just before `stop()` until the original PID returns `ESRCH`. Stream loss triggers teardown internally, so that check starts at the end event. One synthetic follower ignores termination and keeps its pipe open to exercise the one-second forced exit in `Transcript.swift:368`. The 15 s wait distinguishes late termination from a surviving child. The idle CPU sample starts only after exit.

In the five final checks under release builds, forced exits took 1.044, 1.080, 1.052, 1.007 and 1.051 s. The other 20 stop observations took under 45 ms and the 80 stream-loss exits under 10 ms. The shutdown budget is 1.1 s, allowing 100 ms for dispatch, reaping and observation after the forced exit. The largest measured overrun of the one-second timer was 80.3 ms.

The chat harness advances the correction clock once per observed run-loop turn. A one-shot observer signals after AppKit reaches `beforeWaiting`. The observer and an independent 15 s timer share a single completion on the main queue. Withholding the observer in a temporary build failed at the named quiet append. Withholding the display link in a separate headless control identified the pending switch at zero frames. An empty queue of suspended ticks alone does not prove completion because a resumed correction can still be queued on the main actor. The test build tracks the lifetime of the actual aim tasks.

Quiet append and streaming setup require visible rows, follow mode and a gap within 13 points on both turn 36 and the first turn after the corrections finish. The earlier observation still counts if it fails. In a temporary control, a second load on turn 20 renewed the aim. Reporting a 1,157-point gap only on turn 36 failed the check even though the drain on turn 51 measured 12 points and passed on its own. Each load reports its first pinned turn, elapsed time and misses. The table checks still require 12 quiet turns and at most 300 passes. Earlier pages have 15 s to arrive. Interactive geometry has three seconds including 100 ms of stable observations.

### Find during page replacement

The same history can replace all its rows in the turn that selects a match. The scroll view kept the same history identity in `ChatView.swift`, so the lazy stack could use placements from the previous page. Two temporary headless probes on macOS 27.2.1 repeated the final scenarios after the full layout sequence using the production 16 ms correction sleep. Neither failure healed during two additional seconds of observation without input.

- **Long note.** A detour placed the following reply on turn 5. Returning to the note left no mounted rows at offset 28 with a 1,617-point document and a 373-point viewport. In this two-row page, every detour distance except one resolves to the first row (`ChatScroll.detour`). All 13 detours ran. The missing note and following reply also explain both unavailable Show More measurements.
- **Tall reply.** The document was only 10,810 points high. At offset 706 the selected row intersected the viewport, but its top stayed 113,903 points above the viewport. The visibility check therefore reported a hit (`ChatScroll.aim`), the height stayed constant and the first-character match uses row positioning instead of line reveal (`ChatScroll.show`).

Resetting only the lazy stack left a blank quiet append with a zero gap and one mounted row outside the viewport in the third trial. Resetting the scroll view directly also recreated the revision observer. All three stream sizes then stayed at offset zero without a correction.

A temporary build reused the scroll view whenever the replacement retained at least one event. It repeated the long-note and tall-reply cases 20 times keeping only the last mounted reply and 20 times keeping only the first, unmounted reply. In all 40 attempts the note was visible and its top was within 1.5 points. The tall reply landed at zero on all 320 samples. These probes support narrowing the rebuild to disjoint pages. The separate full runs below also required Show More to reappear after Find closed.

`ChatHistory.replace` advances the layout epoch only when a nonempty page shares no event IDs with the previous window. A stable parent keeps the revision and Find observers alive while the scroll view and lazy stack get a new identity. Overlapping pages keep the native views that own text selection and keyboard focus. The harness makes a reply first responder, selects text and checks both after reconnect. It repeats the reconnect with keyboard focus on a tool disclosure.

`ChatScroll` observes the history, layout and anchor epochs, Find revision and availability of the requested context event together. A new layout retires the previous aim, measurements and disclosure pause. On the same history the revision observer issues the follow for the new page. A context request stays pending through the empty loading state. Once the requested event is present, Chat targets it after any layout reset, even when Find has only an unrelated local match. Explicit jumps take precedence over restoring a reading position.

### Reader position across replacements (issue 651)

Chat saves the first visible row and its top relative to the viewport while browsing. Reconciliation skips restoration when the earlier-page control and the rows through that anchor keep the same order, identities and versions. If that prefix changes, `show` checks the placement before scrolling. It restores the offset inside a displaced row or reveals the selected Find line. Returning to a cached conversation uses its own saved position. All corrections share the existing 30-attempt limit. A streamed edit does not replace the layout.

The layout harness runs each case with shared IDs and with unrelated IDs. It checks the end of the transcript for following readers and for readers whose anchor disappears. A retained reply must stay within 1.5 points of its prior position, including when the prefix is removed or the reader switches away and back. A later Find result must keep its highlighted line visible even after relocation. Opening and closing a disclosure each get a separate replacement. The context cases suspend the page read through an empty layout and one also loads a partial page before the result arrives. An empty replacement must clear the viewport and browsing state. The harness then restores the old rows or loads unrelated rows and checks the new tail.

With the production code at `92b5e4b6`, both suspended requests lost the target. The selected reply moved from 2,123 points above the viewport to zero, leaving the highlighted glyphs at points 2,294–2,315 outside the 373-point viewport. Switching back and removing the prefix also moved the reply to zero. An intermediate fix restored the Find position but issued one scroll when the rows were unchanged. The harness now requires zero scrolls for the unchanged reply with Find open or closed.

On M4, 20 consecutive headless `chat-layout` runs followed by three consecutive `make check-app` runs passed on the same app sources. The 23 runs covered 414 reader positions. All 437 initial loads passed both pin observations, including 11 that drained after turn 36. The earlier control missed one 8,000-event pin by 1,386 points. None of the 13,800 streamed revisions in the final series missed the six-turn sample. All 368 tall-reply top measurements were zero. The runs used the machine's available capacity without imposing a fixed compiler load.

Against `a5cab382`, moving the retained reply from row 31 to row 61 left the new view at offset zero with the reply unmounted. Refetching immediately after opening a tool also left the offset at zero, with 11,553 points of content in a 445-point viewport. The regression checks the retained reply within 1.5 points of the top and requires a visible, following tail within 13 points of the bottom on each of turns 37–44 after the refetch.

### Earlier headless runs on M4 (app tree `2049676f`)

Main at `d0943bf4` and the reviewed branch rebased onto it had identical production app sources. The final series started on a rebase onto `0d980ea9`. The app tree stayed at `2049676f` through the rebase onto `b281bd07`. Runs of `sh app/Tests/check.sh chat-layout` were serial with closed stdin and service exclusion. Measurements sampled one-minute load and CPU usage every ten seconds during the harness. The idle group includes runs with mean load at most 5 and other compilers and harnesses averaging less than one CPU core. Main needed 43 attempts to collect 20 such runs. Across all 43, the note failed seven times, reconciliation four times and initial pinning three times. The reviewed branch needed 20 attempts. All 20 consecutive final runs qualified as idle, with mean load 2.99 and no individual mean above 3.85.

Both tall-reply checks require the selected event and a top within 1.5 points on every turn from 37 through 44. The long-note failures each comprised a blank jump, an unavailable note position and unavailable Show More measurements in the same run.

| Failures | Main, idle | Rebased PR before fixes, idle | Final, idle | Final, compiling |
| --- | ---: | ---: | ---: | ---: |
| Long-note jump | 4/20 | 4/20 | 0/20 | 0/5 |
| Long-note top position | 4/20 | 4/20 | 0/20 | 0/5 |
| Show More after Find | 4/20 | 4/20 | 0/20 | 0/5 |
| Tall reply after in-place replacement | 0/20 | 0/20 | 0/20 | 0/5 |
| Tall reply after reconciliation | 1/20 | 4/20 | 0/20 | 0/5 |
| Initial stream pin | 0/20 | 1/20 | 0/20 | 0/5 |
| Pin at turn 36 and correction drain | — | — | 0/20 | 0/5 |
| Retained reading anchor | — | — | 0/20 | 0/5 |
| Find and context override the anchor | — | — | 0/20 | 0/5 |
| Refetch during disclosure | — | — | 0/20 | 0/5 |
| Selection during reconnect | — | — | 0/20 | 0/5 |
| Any failure | 5/20 | 9/20 | 0/20 | 0/5 |

Dashes mark cases absent from the earlier runs. Mean loads for the first two idle groups were 3.37 and 2.89. Every one of the 400 tall-reply samples measured zero. All 12,000 idle and 3,000 loaded revisions had a visible row, follow mode and a gap within 13 points at the six-turn sample. This check does not measure continuous pinning between samples.

Five consecutive `make check-app` runs passed during seven back-to-back `cargo build --release -p airship` builds with fresh target directories. Each load range uses the one-minute average at the start, every ten seconds and at exit. The first-pin columns give the observation turn and seconds from loading the in-memory history. The final column gives the turn on which the harness checked the pin after the 8,000-event correction sequence ended.

| Run | Elapsed (s) | Load range | 2,000 events, first pin | 8,000 events, first pin | 8,000 events, drain |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 | 130.3 | 3.28–10.70 | 6 / 0.184 | 12 / 0.213 | 41 |
| 2 | 126.9 | 9.27–11.89 | 6 / 0.067 | 6 / 0.144 | 31 |
| 3 | 127.6 | 10.14–12.24 | 6 / 0.065 | 10 / 0.151 | 31 |
| 4 | 127.5 | 9.47–11.82 | 6 / 0.193 | 12 / 0.309 | 32 |
| 5 | 127.2 | 9.35–11.60 | 6 / 0.065 | 6 / 0.144 | 31 |

Each run checked 16 quiet loads and three streaming loads. Of 475 correction sequences, 470 drained before turn 36. The other five drained on turns 38, 41, 49, 55 and 59. All passed at turn 36 and at the first drain observation. The latest first pin came on turn 20 while idle. Under load the slowest first pin took 0.309 s on turn 12 of run 4. Its preceding gaps in points were 1,821,514, 3,319 (blank), 2,374, 2,374, 2,374, 840, 1,060 (blank), 1,105, 1,105, 1,105 and 5,088 (blank). The 200 revisions at each history size start only after both pin assertions.

### Earlier chat layout failures (issue 552)

These runs of `ChatLayoutHarness` used in-memory rows and measured the 500 ms limit from the action to the last blank sample. A visible frame between blank samples did not reset the clock. In baseline run 3, a resize in shape 3 took 480 ms to the last blank sample, even though the longest continuous blank was 112 ms. The harness reports each failure immediately with scroll geometry and the mounted row count so earlier failures survive a later stall.

Three consecutive headless runs of `make check-app` on an M1 with the original scroll logic and assertions all failed in chat layout. The first run included a cold build. No fixture wait timed out.

| Run | Full check | Feed resync | Host frame | Transcript event | Failed checks |
| --- | ---: | ---: | ---: | ---: | --- |
| 1 | 344.01 s | 4.52 ms | 4.52 ms | 142.59 ms | Shape 8 earlier paging, tall reply position and first hit |
| 2 | 90.98 s | 5.11 ms | 5.44 ms | 141.81 ms | Shape 4 Jump to Latest, tall reply position and all three hit checks |
| 3 | 83.65 s | 4.18 ms | 3.93 ms | 142.12 ms | Shape 4 load and earlier paging, tall reply position and first hit |

Two product bugs explain specific failures in these runs. The load and paging samples alone do not establish why those jumps went blank.

- **Jump to Latest (issue 581).** In run 2, shape 4 exceeded the 500 ms limit with zero rows mounted. The offset was 142,263 points, exactly the content height of 142,711 minus the 448-point viewport. A zero bottom gap alone cannot establish that the chat is visible.
- **Find after in-place replacement (issue 582).** The harness replaces the transcript in place with three lines above a 4,000-line reply. In run 1, after the three-second position wait, the reply's top was 64,917 points above the viewport with the scroll offset already at zero. The first hit was also offscreen. The check requires the reply to reach the top within 1.5 points.

### Jump to Latest at the estimated bottom (issue 581)

The headless harness counts turns with no mounted event row intersecting the viewport. It also records the last blank turn from the action, so seeing a row briefly cannot hide a later blank landing. For each jump it drives the same correction clock as the quiet append check. It allows 36 turns for dispatch, layout and the 30 corrections, then requires a visible row on each of eight more turns. Jump to Latest also requires follow mode and a bottom gap of at most 13 points throughout those eight turns. Only the two animated sidebar changes keep their normal cadence so the corrections advance with the animation.

The persistent blank did not reproduce on `bf770860`, where follow starts at the last displayed row. In a diagnostic run on each system, we replayed the same 14 seeded histories five times, including shapes 4 and 6. Each replay loaded a history, searched, paged earlier and jumped to latest before resizing or appending another event. On each system all 70 returns ended at the bottom with a visible row. The latest blank sample occurred at turn 8 on macOS 26.7.4 and turn 15 on macOS 27.2.1. We kept the existing correction budget and added no recovery to production.

As a control on macOS 26, a temporary probe gave the row markers empty frames on turn 41 of shape 6. The harness reported that turn as blank even with eight mounted markers and a zero gap (90,615 points scrolled, 91,044 content height, 429 viewport height). The regular `sh app/Tests/check.sh chat-layout` run checks the 14 histories once, three open tool runs, a late page and a return after delivery while browsing.

### Find after in-place replacement (issue 582)

On `2da5cbb7` the tall-reply fixture already replaced the rows in the loaded history after the 14 seeded jump histories. The harness now measures that first Find jump before assigning a reading anchor or repeating the query. A separate check loads 120 events and calls `ChatHistory.reconcile` while following the same session. Both paths keep the history object and replace its rows with three lines, a 4,000-line reply and three more lines. Find selects the prefix of the tall reply in the same turn as the replacement.

Run `sh app/Tests/check.sh chat-layout`. After 36 turns for dispatch, layout and corrections, the reply must be mounted and its top must stay within 1.5 points of the viewport top on each of turns 37–44. The row position comes from the message view in clip coordinates. Offset and document height are the final AppKit readings in points. They can vary even when the reply lands in the same place.

| macOS | Path | Row top on all eight turns | Offset | Content height |
| --- | --- | ---: | ---: | ---: |
| 26.7.4 | Replace | 0 | 331.5 | 124,679 |
| 26.7.4 | Reconcile | 0 | 125 | 134,561 |
| 27.2.1 | Replace | 0 | 395 | 124,828 |
| 27.2.1 | Reconcile | 0 | 615 | 125,228 |

Neither system reproduced the unreachable row or the 125-point displacement. An earlier run on macOS 27.2.1 also put the reply at 0 after reconciliation, with an offset of 125 and a content height of 124,761. We kept the existing production scroll logic and correction budget.

The first full app check missed the bottom by 1,157 points while loading the 2,000-event stream, before the Find cases ran. The final harness keeps the new measurements local to the two Find jumps. The full rerun passed with the same streaming limits and all 19 Jump to Latest checks.

## Late tool results (issues 158 and 159)

A completion updates the displayed or deferred call in place. When the call predates the loaded tail, keep its update within the existing deferred count and byte limits. Exclude these updates from the new message count and reconnect overlap checks. Paging supplies the call position, even when an older follower already appended the same ID. A page captured while the tool was running must preserve a completion received in the meantime.

For Codex scripts, the completed item and script output share one row. When both arrive in one update, the completed item keeps the original call’s position in either order. If the item arrives first, the cursor retains the script call within the same 8 MiB replay budget so a later poll can consume the redundant output without resetting history.

If the call falls outside the reader’s 8 MiB pending window, both adapters request a fresh tail on an unmatched result. This uses the existing reset path and keeps recovery within the normal tail read budget.

## Claude agent progress and turn output (issue 556)

Claude Code 2.1.358 writes each agent to `<session>/subagents/agent-<id>.jsonl`. The `toolUseId` in the matching `.meta.json` names the parent call, so progress attaches by call identity and never by description or order. Missing or unreadable files leave `progress` out.

A process-wide cache holds the read position in the main transcript and in the agent files for up to 64 sessions. Beyond 8, a session not read for 60 seconds is dropped at the next read, so sessions being polled keep their positions. Each read reports at most 32 agents. When more exist, finished agents give way first. That choice needs each agent's status, so a scan of the main transcript keeps up to 256 agents and narrows to 32 only after their files are read. A finished agent that gave way keeps its last progress in the cache, within the 256 limit, so every follower that already knows it gets its last change. Live polls do not read its file again unless an older page finds that it was resumed. Agents that gave way are the first to leave at the limit. A running agent beyond the 32 is dropped and gets no further live updates. A read parses at most 8 MiB of agent records. Progress gets what the page read left of the 1.5 s budget, so a slow cold read can return without progress or a turn count, and the next poll supplies them. An agent whose file is not read to its end reports no progress until a later read catches up. A cold cache starts 8 MiB before the end of the main transcript and extends to 64 MiB only to find the last user prompt. An agent launched before that range gets no live updates once the cache is cold, whether from a service restart, cache eviction or a cursor reset. A page containing its call still shows its progress.

A call without matching metadata, such as a failed launch, triggers a scan of the agent directory only when the directory's modification time changes. Scans repeat for 2 seconds after a change, because metadata can still be partly written and a second change can share the same timestamp. Reading an older page keeps the read positions of the agents being followed.

A first read, a cursor reset or a dropped cache entry parses that range again, also for a session without agents, because the turn count needs it. Measured per session on an M4 Pro with an optimized build: about 11 ms when the last prompt is within 8 MiB, and about 103 ms when the search covers 64 MiB. An idle poll with a warm cache takes under 0.2 ms. Nine sessions polled in turn stay warm at about 0.3 ms per round, against about 100 ms when every read is cold.

The cursor ends with an 8-digit fingerprint of each agent's last reported progress. Follow compares it with the current progress and re-emits only changed calls, rebuilt from the call and its latest result. A row sent without progress carries no fingerprint, so its progress follows once the agent file is readable. The cache therefore holds no delivery state: followers advance independently and a service restart repeats nothing. Agent files do not wake a follower, so progress arrives with the existing one second poll. This also limits updates from a busy agent.

The agent's own transcript decides its status. If its last record leaves it running, a later task notification, or a failed or interrupted parent call, settles it. New agent records after that notification mean it was resumed. An agent that dies with its session and never gets a notification stays `running`.

`turn_output_tokens` counts each native message once, although Claude repeats the usage on every record of a message. Only user prompts restart the count. Tool results, task notifications, interruptions and compaction summaries do not.

## Codex message identity (issues 152 and 153)

A completed `UserMessage` can be the only record of a prompt. Chat keeps the first visible record's native ID (or byte offset), timestamp and source offset so the queue and attachment lookup can use the original receipt. Within a turn, each response pairs with at most one completed item with the same text. Repeated records of the same form remain distinct. Without a shared turn ID, text alone cannot pair prompts. Receipt validation and delivery confirmation remain independent of display pairing.

A nonempty `task_complete.last_agent_message` or an `agent_message` marked `final_answer` can supply the assistant row. An unmarked agent message alone can be intermediate. Matching forms of the latest answer share the first row until a task starts, the turn is aborted, a different answer appears, or a new prompt lacks a matching turn ID. Assistant commentary leaves pending prompts intact. A late matching prompt record also preserves the pending answer.

Incremental reads reuse the cursor's existing 8 MiB replay budget to reconstruct pending pairs, with at most 128 prompt entries and one answer held by the parser. The cursor starts replay at the earliest eligible offset across both kinds of pending messages. Older entries outside the budget do not displace recent ones. Replay emits only new rows. At end of file, an idle poll validates the cursor before reusing its replay offset without parsing history again. A changed history resets the page even if the header and file length match.

Retained search saves bounded message digests, source flags and offsets alongside the index position in one transaction. Each resumed pass restores that state. Completion, source replacement and removal discard the checkpoint.

## Antigravity steps (issue 557)

Each line is one step. Its records carry no session ID, so the directory named after the session establishes ownership, and a record without a type and a numeric `step_index` owns nothing. Row IDs come from the session and step index. They stay the same when Chat moves from the compact file to the complete one.

Tool calls have no IDs. A result belongs to the call of the preceding model step at its step offset, not counting messages inserted in between. agy can log an invalid call before its siblings, so file order alone would swap parallel results. Only when recorded steps leave no offset to compute does the result go to the oldest unanswered call. An offset outside the call list, or one naming an answered call, gives the result its own row. A call that never gets a result stays running.

A command sent to the background names its task ID in its output. The row ends at the system message sent by that task: an exit code sets success or error, the recorded `finished` form counts as success, a message starting with `failed` is an error, and a cancellation marks it interrupted. Any other message only shows that the task stopped, so the row reads "Unconfirmed". An exit code is read only from agy's own report, above the command output. Killing the task, or the notice that all background tasks were stopped, also marks it interrupted. `CANCELED` and `INTERRUPTED` results are interrupted (issue 586). Every other result status except `DONE` and `RUNNING` is an error. These forms come from the spike on issue 557 and the transcript reader shipped inside agy 1.5.29. Live sessions confirmed single calls, two parallel calls and background completion.

The two cancellation spellings come from the agy 1.5.29 binary, not from a live cancellation. Its step status enum has `CORTEX_STEP_STATUS_CANCELED` and `CORTEX_STEP_STATUS_INTERRUPTED`, its templates print "Step was canceled" and "Step was interrupted" for them, and its changelog says such steps are written to both transcript files. Transcripts record the other statuses without the enum prefix (`DONE`, `RUNNING`, and `ERROR` in agy's own reader), so these two are read the same way. The enum has no `CANCELLED`, so that spelling is not mapped. `HALTED`, `INVALID` and `CLEARED` are in the enum too, but nothing shows what they mean in a transcript, so they stay errors. The wording of a failed or cancelled background task message could not be confirmed either.

agy has no separate system prompt, so Airship sends its preamble at the start of the first prompt. Chat compares the row at step 0 with the whole text composed for the launch that owns the session, using the same function as the launch. On an exact match it shows only the operator's prompt, or no row if there was none. Any difference leaves the row as recorded. Later rows are never changed, so the preamble sent again when a session is resumed still shows.

A cursor resumes from the latest model step within the 8 MiB replay budget. If a read starts after the call, its result asks for a fresh tail as the other adapters do. So does the end of a background task whose call is neither open nor known to have ended. The cursor replays recorded task endings, so further messages about the same task do not reset Chat again. Nothing before the start of the file or a notice that all tasks stopped can still be running. Retained search saves the model step beside its index position for the same reason.

The observer identifies the session by its open conversation database and watches the transcript once it exists. Edits show their input without a diff, because no write arguments were recorded. Unknown step types are skipped. The `chunks` folder beside the transcript is not read.

## Cursor rollover and older event expansion (P19 and P20)

A follow or after cursor covers at most 64 MiB and replays at most 8 MiB of pending context. At rollover the reader first checks the cursor scope and bounds. The delta stays provisional until the entire previous range passes verification, including the prefix leaving the window. If the delta reaches the sampled file length, both SHA-256 states consume the shared bytes from one read. The new digest then incorporates the append. A short batch or incomplete final record keeps the separate hash over the actual committed window. A mismatch discards the delta and resets to a fresh tail.

Expansion validates the complete first record, including its newline, within the 16 MiB line limit. The 4 KiB cursor prefix still determines scope. A foreign or malformed header fails expansion. A Claude header without a session ID requires a scan from zero and a matching ID by the requested row. Only a matching main-session `session_meta` establishes Codex ownership. If a scan cannot establish ownership of the requested event, expansion returns `invalid_value`.

Only tail and expansion reads that cover the file from byte zero through the sampled end can supply hints. A backward page may miss a session change or model context, or stop between script output and the completed command. It never supplies hints. The index keeps up to 16 pages of 512 positions and event fingerprints with FIFO eviction. It stores no transcript text. The key includes adapter, path, session, device, inode, header fingerprint, length and change and modification times. An append invalidates prior hints.

Replay starts at zero with the current parser and receipt authority. The last update must start within 8 MiB, and the reader consumes that whole record. Assistant hints require a model. Without a hint, the last 8 MiB can answer only a user row when the scan starts with positive session evidence. Missing ownership, an open tool, pending script detail, partial input, parser uncertainty or a mismatched replay forces a full scan. Expansion checks the path again before accepting a result or a miss. A changing source gets one retry and then reports a revision conflict.

### Logical read budgets

These are calculations from the synthetic fixtures and assertions for the gate. No runtime timings or disk measurements were collected. The cursor counter covers hash input reads. The expansion counter includes buffered read-ahead during scans. Both exclude the separate header reads, which can add a full first record during expansion.

| Fixture | Separate reads or cold scan | Expected with reuse |
| --- | ---: | ---: |
| Full 64 MiB cursor, 70,613 B appended | 134,217,728 B | 67,179,477 B |
| Full cursor, short batch or torn final record crossing the limit | 134,217,728 B | 134,217,728 B |
| Early tool pair in a 10 MiB transcript | At least 18 MiB | At most 64 KiB |
| Early 64 KiB message before a 17 MiB record | Tail plus scan from zero | At most 128 KiB |

## Follower startup (issue 138)

A failed process launch or a 30-second wait without a first page ends the follower. Deliver the failure and end together so the session releases the dead reader and can reconnect while the selected unit remains live and visible. Only a read is retried. An explicit retry or a different projection gets a fresh retry budget. For automatic retries, the 20-second stability period starts at the first accepted page. Counting time spent waiting for that page would let every timeout renew the four retries.

## Outstanding follow reads (P14 and P15)

An empty follow page with an unchanged cursor can wait up to one second. A matching unit notification, broadcast lag or a confirmed file change triggers one fresh read within that same deadline. Recheck the caller and any helper scope, then look up the original unit by ID and use its current launch, session and projection. The normal follow reader handles cursor resets, complete records and receipts. If the deadline wins, return the initial empty page. The next request resumes from its cursor.

A missing transcript keeps the follow request’s cursor until the file returns. The reader then validates that cursor against the file and resets the page on replacement. Each service admits up to eight blocking refresh jobs across file reads and receipt projection. The deadline includes waiting for a permit. Timeout cancels queued jobs, and running jobs hold their permits until they finish.

The native watcher signals subscribers before the observation queue runs. Each waiting follower checks the file stamp at most once per 40 ms, matching the client’s minimum request interval. Bursts share a pending notification, so the last write still gets checked. No timer runs for a quiet file. The service tracks up to 1,024 subscribed paths and keeps the existing hook, observation and timeout fallbacks. Working sessions still use the 500 ms floor for observation work.

A single-threaded synthetic probe used the macOS kqueue callback, subscription and wait code with a local JSONL reader. From the write that completed each line to the parsed event in the outstanding reply, 40 events measured 132 ms median and 183 ms p95. All 20 unterminated writes produced empty replies and each subsequent newline delivered the row once. Four idle waits made zero refresh reads and used 2.6 ms of process CPU over 4.30 seconds, including startup. These timings exclude service authorization, runtime parsing and bridge transport.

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

## Sent attachments (issues 167 and 168)

History keeps only image descriptors. Inline base64 sizes count decoded bytes, excluding URL metadata and padding. References without payloads have a null size and display “Unknown size”. A known zero remains distinct. Pathless chips show the attachment name and size in help. Only nonblank host paths enable copying, preserving the exact path on either host.

## Confirmed attachments (issues 161 and 162)

Current and indexed Chat replace a native user row with the original prompt and attachment descriptors only when the receipt matches the path, device, inode, byte offset, event ID, timestamp and observed display text. Older receipts without display text use the submitted text. Whitespace tolerance belongs to delivery confirmation. The history reader compares the recorded evidence exactly. The latest receipt attempt for a session participates in the index stamp so a new read can refresh an already indexed transcript even when its file is unchanged.

A live cursor remembers the IDs and offsets of up to 32 recent unconfirmed user rows containing the host reference instructions. Header detection ignores whitespace under the same rule as `NativeWhitespaceV1`. The cursor keeps the newest complete entries that fit within the mobile `after` limit of 1,024 bytes, counting the whole cursor including agent fingerprints. These entries are lookup hints. On confirmation the reader parses the corresponding native record again and applies the same checks before emitting a replacement under the existing ID. It retires that entry from the next cursor. This also works when no bytes were appended. A cursor reset discards the pending entries. Neither lookup nor refresh submits input.

## Large active transcripts (issue 323)

The Claude and Codex live readers keep a running hash of what they have read and audit it against the file.

- Growth first compares the last 1 KiB already read. A mismatch, a shorter file, another inode or a change without growth resets the reader.
- While the transcript reports a running turn, new records are read immediately. The audit continues from its previous offset by 8 KiB per append, or 128 KiB per quiet read. An append during an audit marks it stale, and a fresh pass follows it, so a rewrite behind the audited offset is found by the next pass.
- Once no turn is running, the read stays incomplete until a pass that started after the last growth has covered the whole prefix. A rewrite that preserves the tail can therefore be shown during a turn before the audit finds it, but a finished turn is not reported as ready until its prefix is verified.
- An interrupted Claude turn records no end, so its audit does not hold the read incomplete while the turn may still be running. Once a quiet reply would make the unit idle, an unfinished audit defers that reading and requests follow-up polls until the prefix is verified (issue 361). The same rule covers a quiet Codex reply without a recorded end, and a unit whose hook already reported idle: its label may say idle, but the reading stays incomplete, so nothing treats it as ready. Follow-ups stop when the audit finishes.

## Claude reminder examples (issue 163)

Chat preserves literal `<system-reminder>` spans, including a whole message made of markup, when a confirmed native receipt matches the unit, session and event ID. Both current and retained reads check the transcript file identity, the submission's starting offset and the complete message using the delivery attempt's receipt rule. The check happens before filtering and paging so a markup-only message keeps its original event ID. Runtime metadata and unverified reminders continue through the usual notice and reminder filters.

When a reminder has no receipt, the follow cursor records the latest receipt revision for that unit and session. A new confirmation in that scope resets the next follow or after read to a fresh tail, even if the file is unchanged. This can also refresh the tail when a different message in the same session is confirmed.

The retained index shares each runtime and session across units. It checks matching receipts from all retained owners and refreshes the projection when their receipt revisions change. The source and message checks still apply to each candidate. Verification uses the durable delivery record independently of the bounded attachment cache.

## Codex Chat (issues 157, 160 and 164)

A completed script awaiting its first command detail keeps the script start in the cursor's bounded replay window. Retained indexing checkpoints both the active script and the completed script awaiting detail, so a pause on either side of the output preserves the original row ID. That first detail replaces the script row. Further commands keep their own IDs. A nonempty aggregate supplies command output when available. Otherwise Chat labels separate stdout and stderr sections when both have content and preserves a lone stream verbatim.

For a legacy prompt starting with a context marker, current and retained Chat use the same confirmed submission checks as Claude reminder examples. The full text must match the delivery attempt. Explicit runtime context stays hidden. Confirmation refreshes cursors and retained history even without an append. When a confirmed `event_msg.user_message` arrives first, Chat displays it under the receipt ID. Matching response and completed-item records share that row. If the confirmed event lacks a turn ID, the first matching copy with a turn ID supplies it. Explicitly different turns remain separate.

## Markdown tables and expanded tool details (UI37, UI41, UI45)

A native table can contain up to 512 cells, including the header and empty padding. The parser checks the rectangle before padding any body row. Larger tables display as selectable monospaced source so copying preserves pipes, escapes, inline markup and whitespace after normal line-ending and container handling.

For streamed Markdown, reparse from the last top-level block that started before the final two lines. This keeps a possible header and its preceding paragraph available while the delimiter can still turn into a rule, a list or a table.

Tool input and output stay inline through 24 lines. The 25th line, including an empty trailing line, or a wrapping estimate of at least 25 lines at 60 UTF-8 bytes per line activates the 360-point scaled scroller.

## Find in Mac Chat (UI43, UI44, UI46)

Find counts up to 1,000 occurrences per event. Tool matches follow the displayed title, arguments, diff and output in that order. The title falls back to the tool name. Empty argument objects stay hidden unless supplied as preview text. Each field has its own UTF-16 ranges and occurrence numbers, so a change to an earlier field leaves the selected result identifiable. A match opens the tool for the duration of the selection without changing the user's saved disclosure choice.

A Find command uses the same bounded scroll attempt as a row jump. Once the lazy stack places the target, the selected text view supplies the line fragments for the highlighted glyphs. Chat reveals those lines inside a scrolling detail first and then in the transcript. A code language match uses the fence header line. The attempt shares the row jump's correction limit and cancellation on interaction. Layout callbacks never start a new attempt.

Each mounted message view reuses its assembled Markdown while the prepared document identity, tone, theme revision and zoom level are unchanged. Stepping through matches changes temporary marks and preserves text storage, measurement and code views. The assembled message lives with the view and adds no entries to the retained history.

## Fenced code in chat (issue 17)

Each fence keeps a header newline, its text and a terminator in the message's storage, with an opaque code view drawn over them. The outer view keeps the pasteboard text. The code view mirrors the outer selection.

- Trailing newlines are trimmed from a message. A final empty fence keeps its header and one blank line so the block stays visible while a reply streams.
- Find counts matches in a fence's language label before those in its code. This matches the source order and keeps the current match aligned. Info string words after the language are not displayed, so matches there have no highlight.
- Making a match current scrolls its code block sideways once. Streaming updates leave a manual sideways scroll alone.
- A trackpad gesture belongs to the block or the transcript from its first movement through momentum. Zero-delta events at the start wait for that decision. Wheel events without a phase are routed individually.
- Copy buttons are listed as accessibility children of the message. Increase Contrast adds a one-point border around each block.

## New Thread on Mac

New Thread has one local scratch draft. Text and staged files are saved after 300 ms without an edit. A serial background writer encodes and writes the snapshot. Switching away, starting a thread or lane, and quitting flush the latest changes before continuing.

Reopening the draft gives it a new owner even when it inherits an unconfirmed request for retry. A launch records the owner it submitted. Edits during launch also get a new owner. Success clears the saved snapshot only if the submitted owner still holds it. If a newer draft still shares the completed request, keep its text, files and launch choices and release the retry information immediately, even if the user has left the composer. A different unconfirmed request keeps its own retry information.

Start lane checks the selected role, reference and machine connection both when enabling the button and when submitting. A disconnect keeps the reference for reconnection.

## Typing in Mac Chat (issue 234)

A session is typeable unless it is a lane, a command or finished. `caps.oneshot` decides whether a unit is a lane; without it, the `lane` role does. A parent, `caps.inbox` and current activity do not affect typing, and the service reports any refusal. There is no local override to press, so a new session ID or an app relaunch changes nothing. `ComposerState` holds the rule, the copy and the actions; `ComposerNotice` renders them in the composer, the footer and the command detail.

Decisions beyond the issue text:

- `process_kind: command` marks a command, because the service sends `process_kind` rather than `kind`.
- A move overrides a stopped activity, since the source stops partway through. It lasts until its state is `done` or `rolled_back`. The destination is `move.to`, falling back to `peer`.
- An unreachable host takes precedence over a move. Lanes, commands and stopped sessions keep their own copy while offline; Restart is then disabled and Open Terminal stays enabled.
- Message Orchestrator opens the nearest typeable ancestor, so a command started by a lane reaches the orchestrator above that lane. Parent references resolve by unit ID or name, including on another host.
- A session missing from its host's list offers Retry and Open Terminal. This includes a session closed or replaced while its chat is open; its draft stays editable and Send stays blocked.
- Before the first connection failure, startup says it is connecting and offers Open Terminal. The offline copy is kept for failed connections and unreachable or stale hosts.
- `make check-app` builds the app package to run `ComposerStateHarness`, so store behaviour is covered without opening windows.
- The Send Message sheet applies the same rule and keeps its text when it refuses.

## Compact queue rows

Unit rows omit recent delivered messages. Chat reads the full queue when a local input disappears from a row and its outcome or native receipt is still unknown, including sends confirmed immediately. A failed read retains the local input and retries; a known native receipt, settled conversation control or terminal draft placement does not trigger another read. The native receipt lets Chat settle the local input against the transcript without submitting it again.

## Progress notes and tool runs in Mac Chat (issue 555)

Mac Chat presents a turn the way the agent's terminal does: notes read inline and adjacent tool calls fold into one line. This is a display grouping in the client. Retention, payload budgets, paging, find results and row jumps still operate on events.

**Notes.** A `thinking` event renders its text in the secondary tone. Up to 600 characters show in full. A longer note shows its first 4 laid-out lines with "Show more", then "Show less" once open. A selected find match shows the whole note and hides the button until the selection leaves it. This is intended on Mac and iOS: the match holds the note open, so "Show less" could not fold it. A note the transcript truncated keeps its button for the full text ("Load full message" on Mac, "Show full message" on iOS) while clamped.

**Runs.** Two or more adjacent `tool` events form a run. Any other event between them splits it. A single call keeps its plain row.

- The summary counts calls by category in first-seen order, joined with commas, with the first word capitalised.

| Category | One | Several |
| --- | --- | --- |
| `shell` | ran 1 shell command | ran N shell commands |
| `read` | read 1 file | read N files |
| `edit` | edited 1 file | edited N files |
| `search` | searched 1 time | searched N times |
| `web` | fetched 1 page | fetched N pages |
| `task` | started 1 agent | started N agents |
| `plan` | updated the plan | updated the plan |
| anything else | used 1 tool | used N tools |

- While a call is running, the row has a spinner and a second line with the title of the latest running call.
- Failed, interrupted and unconfirmed calls count in their category and again as "N failed", "N interrupted" or "N unconfirmed". Their own rows stay under the summary while the run is folded.
- A selected find match opens its run until the selection leaves it, without changing the saved state. When find closes and the run folds, Chat returns to the first visible row, or to that run's summary if the row is now hidden.
- On Mac and iOS, toggling a run or call that a find match holds open saves it as closed, because the reader acted on a row shown open (issue 602). It stays open until the selection leaves it, then folds even if it was saved as open before. Toggling never saves it as open.

**Turn line.** An active turn with two or more tool calls after the last loaded user message adds "· N tool calls". Without a loaded user message, all loaded calls count.

Decisions beyond the issue text:

- The saved open state holds a key for every call in the run when it was opened, in the history's expanded set. Any one of them keeps the run open, so it survives growth at the tail and earlier calls paged in at its head. When trimming or paging evicts part of an open run, the retained call next to the cut takes over the key, so the run stays open however long it grows (issue 575). Other keys are pruned with their events.
- Opening a single call also marks its run as open, so a second call arriving does not hide the details being read.
- A summary row's ID comes from the run's first event. Scrolling to a hidden call goes to its summary. If earlier calls join an open run, a saved summary anchor resolves to the call it was named for, so paging keeps the reader's place. In a folded run it follows the summary.
- Folding a run removes rows that may fill the screen, and the last visibility report can still name them. The scroll aim ignores rows hidden by a fold when it decides whether the transcript is blank. Folding a run whose summary is off screen scrolls to that summary. Collapsing a note or other row whose top is above the viewport scrolls back to that row, unless a selected find match keeps it open.
- Expand / Collapse Tool acts on the run when the selected call is hidden inside one, and the run then becomes the selection, so pressing it again folds the run.
- A transcript update can remove the selected find match and move the selection to another event. While browsing, Chat scrolls to the new match if the old one was on screen or leaving it folded a row that was. Earlier calls joining a run at the top do not count. Otherwise the reader has moved on: paging keeps its anchor and a live tail keeps following.
- The turn tally is hidden while the live tail is not loaded, because the last loaded user message may belong to an earlier turn.

`ChatRunHarness` covers these rules, and `ChatLayoutHarness` opens, folds, searches and leaves long runs at the start, middle and end of a transcript, and collapses a tall note from its last lines. Run them with `app/Tests/check.sh chat-runs` and `app/Tests/check.sh chat-layout`.

## Agent progress and turn figures in Mac Chat (issue 556)

Chat shows `tool.progress` on a task row, `turn_output_tokens` and the unit's context fill. Every one of these fields is optional. A missing or malformed figure shows nothing, never a zero, and never costs the event that carries it.

**Task rows.** A second line under the title reads "12 tool calls · latest title", with either part left out when absent. The row has one spinner and one status label, in its header like any other tool row. They follow the agent when it reports `running`, also after the call itself returned `ok`. Otherwise a failed or interrupted call keeps its own status, and any other call takes the agent's. A failed background agent therefore reads "Failed".

An agent that dies with its session keeps the status `running`. When the unit is stopped, done, failed or gone, or the reader is in an earlier conversation, a running task row has no spinner and reads "Stopped". An idle unit keeps the spinner, because background agents run between turns. If the unit restarts in the same session, such an agent reads as running again, since the transcript cannot tell the two apart. Other tool rows are unchanged.

**Paging (issue 605).** An earlier page can be read while an agent runs and arrive after its final update, which the follower sends only once. When the page shows a call running by the task row rule above, keep the held or displayed version if that one has settled, or if it is also running with at least as many steps. Otherwise the page wins. A tie keeps the version from the follower, because the follower still delivers anything newer.

**Folded runs.** A task call counts as running, failed or interrupted by the same rule. While an agent runs, the folded run keeps its spinner, and its second line shows the latest running call with that agent's progress: "title · 12 tool calls · latest title". Only one agent shows there; open the run to see each. A failed or interrupted agent shows its own row under the summary. Find does not search progress text, because it is replaced as the agent works.

**Turn line.** After the elapsed time and the tool tally an active turn adds "· ↓ 57.9k tokens". The count comes from the latest page or follow line, so it stays current while reading earlier messages. A line without the count clears it. An agent's own calls and tokens are in neither figure. A count of zero is hidden until the first output arrives.

Context fill sits at the trailing end of the same line as "41% of 1.0M", from `ctx_tokens` and `ctx_window`. It needs both figures above zero, and any runtime that reports them gets it. Percentages round to whole numbers, below 1 reads "<1%".

| Tokens | Format | Example |
| --- | --- | --- |
| below 1,000 | exact | 999 |
| 1,000 to 999,949 | thousands, one decimal | 57.9k |
| 999,950 and up | millions, one decimal | 1.0M |

`ChatRunHarness` covers these rules from parsed protocol lines, and `ChatLayoutHarness` checks that a growing agent row keeps the transcript at its end and that progress on a visible agent below the reader's first row, or on one far above the reader, leaves the reader's place alone.

**Known gap.** When the lazy stack still has an agent's row placed just above the viewport, its first progress line adds 22 points and pushes the reader down by that much. Nothing corrects the offset. When the stack has already dropped that row, the place holds. Three of ten harness attempts with the agent directly above the first visible reply moved, all with the row still placed, so the harness does not cover that position.
