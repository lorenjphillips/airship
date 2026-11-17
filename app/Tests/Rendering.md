# Rendering regression harness

Run on an authorized Mac with a display, from the repository root:

```sh
mkdir -p .renders/checks
AIRSHIP_RENDER_MATRIX=1 TMPDIR="$PWD/.renders/checks" ./app/Tests/check.sh rendering
```

The runner builds the production views in a disposable application with synthetic
CLI responses and directory listings. Its sandbox denies network access, service
management and writes outside its disposable directory. It needs no installed CLI.
Successful runs print JSON timing reports and delete their build products. Failed
runs retain evidence; copy the small report and remove the disposable directory
before retrying, especially on a disk-constrained machine. The matrix runs the
500-entry quick comparison followed by the full 20,100-entry fixture in one build. No screenshots or real conversations are used.

The default fixture has 3,000 transcript events, 800 threads and 20,100 file-tree
entries. Events include paragraphs, markdown tables and code blocks. The harness
drives `ChatPane`, `UnitWorkspace`, `SidebarView` and `ExplorerPane` inside native
windows, lists and split views. Posted wheel events pass through an application
event monitor to their designated scroll view, avoiding dependence on the physical
mouse position. Assertions require the events to move the content.

Checks cover visible text glyphs, nonempty row frames, bounded visible row counts,
finite offsets intersecting the document, stable transcript IDs and unchanged text
view identities. It also checks rendered streaming revisions, sidebar scroll-to,
explorer keyboard disclosure, window resizing, queue/working rows, thread and mode
switches, follower restarts, session/model/effort changes and missing-unit snapshots.
Lifecycle checks wait for the expected synthetic session before inspecting its
viewport. These are sampled layout checks, not a recording of every compositor frame.

`AIRSHIP_RENDER_QUICK=1` shortens the loops. `AIRSHIP_RENDER_FILES=4` reduces the
explorer to 500 entries for a practical comparison with the original recursive
implementation. `AIRSHIP_RENDER_BASELINE=1` records failures without a failing exit
status; use it only when measuring an old implementation. A baseline copy needs the
injectable `ExplorerPane` initializer, but no rendering or cache changes.

`*.main_ms` measures main-thread CPU from the triggering mutation/event through the
next layout sampling interval. `*.wall_ms` includes a 25 ms minimum settling window,
so it is not a frame-rate measurement. Chat-only and navigation-only status phases
separate their costs. Idle CPU and footprint use the same `LiveMetrics` functions as
the live check, after a quiet period, over three seconds. Run timing comparisons
without concurrent builds.

## Reproduced failures

On the original implementation, pause the injected directory scanner, then apply a
status snapshot without the selected unit. The working directory becomes absent
while the explorer root is unchanged. `ExplorerListings.configure` cleared all
cached children immediately: the native explorer fell from 501 rows to its single
header. The replacement retains same-root rows until each scan completes, while
still fencing obsolete results and clearing the cache when the root changes.

The recursive `AnyView` tree and observable reads inside each row also made large
trees expensive to enumerate and diff. A 20,100-entry baseline did not reach its
first settled render within 94 seconds before the test process was stopped. Stack
samples showed recursive SwiftUI list diffing; intermediate samples exposed repeated
Observation registration when shared state was read in every row. The replacement
uses a cached flat sequence, path identities and values captured outside `ForEach`.
Keyboard disclosure now has one list handler operating on the selection.

The large run reproduced a persistent blank chat after repeated resize, queue and
mode transitions. The model retained 3,000 events, but the native clip offset stayed
at 977,070 points after the lazy document shrank to 701,312 points. The viewport was
still empty after another half second. The existing geometry observer compared only
offset and top/bottom flags, so this height change could leave its observed value
unchanged even though the viewport was entirely outside the document. It now includes
that invalid state and recovers by scrolling to the last real row's stable ID.
Removing bottom size anchoring instead broke streaming follow behavior, so the
existing normal anchors are preserved.

Changing one transcript event also republished the entire item collection and
subscribed spacing to every event. Persistent observable items now update only the
affected row, and the revision observer lives outside the main chat body.
`TranscriptHarness.rowInvalidation` checks these dependencies directly. Text-view sizing is unchanged. Follow delivery now batches updates over 16 ms,
with the existing byte/event limits and cancellation fences. Completed top-level
markdown blocks retain their parsed values and attributed text; only the last block
is reparsed on append. Non-prefix replacements restart parsing. Character-by-character
comparisons cover fences, tables, nested lists, quotes, Unicode and CRLF.

The resumed lane also exercises a suspended transcript read during warm thread
switches and session rebinding. `ChatTimeline` retains up to eight inactive
conversations, with aggregate limits of 3,200 items and 16 MiB of source text/diffs.
Its identity includes host, unit, conversation revision and runtime; launch/session
rebinding within that conversation preserves rows. Restoration is synchronous in
selection/status handling, before the follower restarts. Prepared rows, disclosure
state, browse mode and the visible row anchor survive warm returns. Rebound pages
retain browse mode when the saved anchor is still present. New conversation
revisions and uncached threads start empty. A same-conversation empty refresh keeps
known rows. Invalid or mismatched protocol records still follow the existing explicit
recovery policy. Queue and send-policy data flow remains authoritative and unchanged.

Local explorer scans and watcher setup run off the main actor. Up to 128 directory
notification sources coalesce changed paths over 50 ms; only paths without a watcher
use a 30-second fallback, at most 32 paths per tick. Collapsed paths and closed
inspectors release watchers. Closing retains valid cached rows; reopening fences
late results with fresh scan tokens and refreshes those rows in place. An event
during an in-flight scan queues one bounded follow-up scan. Remote hosts show an unavailable-folder message and
never render local listings. A remote listing API is intentionally absent.

`RenderStateHarness` covers cache identity, eviction, empty refreshes and transient
activity. Display-only activity retains the last known state for one second of
`unknown`, then expires; known transitions remain immediate. The existing working
mark gains elapsed time based on the reported activity start (or first observation
when absent), with a one-second timeline scoped to that line. Approval/input waits
have separate labels. The service and mutation eligibility use the raw snapshots.
`ExplorerListingHarness` verifies real disposable-directory create/delete events,
scan isolation, identity and stale-result fences.

## Measurements and validation

M4, macOS 15.7.9, Swift 6.1.2, debug builds. The original baseline was recovered
from the interrupted lane's `before-final-small` report. The comparison uses 3,000
transcript events, 800 threads and 500 explorer entries with the same quick timing
phases. The full fixture uses 20,100 explorer entries and longer loops. Values are
mean main-thread CPU milliseconds per mutation or posted scroll event through the
next layout sample, not compositor frame durations.

| Operation | Original, 500 entries | Final, 500 entries | Final, 20,100 entries |
| --- | ---: | ---: | ---: |
| Stream delta | 32.75 | 13.78 | 20.05 |
| Chat scroll event | 10.91 | 14.09 | 44.01 |
| Sidebar scroll event | 32.73 | 37.28 | 67.45 |
| Explorer scroll event | 29.35 | 43.83 | 115.19 |
| Chat-only status update | 15.79 | 10.44 | 12.34 |
| Navigation-only status update | 2467.47 | 500.59 | 585.60 |
| Resize at transcript bottom | 404.86 | 205.72 | 605.62 |

The final runs passed 178 and 602 viewport samples respectively. They include a
mid-list status/refresh check that requires the same first visible row and an offset
change below one point. Programmatic sidebar jumps use an explicit center anchor;
the previous implicit anchor reproduced a short landing after browsing midway through
the list. The last-row check allows up to 80 posted scroll events while retaining the
requirement that the actual last row becomes visible. Eight events were insufficient
for a moving 20,100-row list whose estimated height was still changing.

The full parser versus incremental update microbenchmark (300 completed markdown
blocks, 100 revisions, optimized build) measured 0.72 versus 0.17 ms per update.
Completed block reuse and the 16 ms delivery batch do not eliminate native text
layout costs. Large live code/table tails still require reparsing that tail.

Idle CPU was 0.001 seconds over three seconds in both final fixtures. Footprints
were 143.2 MiB and 304.9 MiB, with measured changes of -0.09 MiB and -0.05 MiB.
The harness waits for local tree restoration after the remote-host check before
sampling idle; otherwise that sample measures reconstruction, not idle. These are
synthetic, short-duration measurements. The recovered small baseline recorded 108.6 MiB. The added cache/switch coverage
changes retained state, so these results do not establish unchanged live-service
memory usage; the final small fixture has a higher absolute footprint.

Streaming, status and resize costs improve against the recovered baseline; scroll
costs do not improve uniformly. In particular, navigation at 800 threads and scrolling
the full explorer still exceed a 16.7 ms frame budget. The native lists remain the
main measured limitation; this report does not claim smooth 60 Hz interaction at
all fixture sizes. A sampled large run showed SwiftUI enumerating explorer rows.
Isolating the local list from unchanged parent values reduced the large navigation
status phase from roughly 730 to 586 ms, while preserving native List behavior.

Validation completed:

- Contained `swift build` via `Tests/check.sh build`, plus final rendering builds.
- `Tests/check.sh harnesses`, including parser/stream, row observation, explorer,
  protocol, drafts, shortcuts, permissions and existing focused checks.
- `Tests/check.sh full`: render-state checks, 117 app-data checks, 68 transcript
  recovery checks, 674 conversation lifecycle checks, and the dialog, attachment,
  draft, reservation, control-receipt and reliability suites.
- `Tests/check.sh explorer` after the watcher and cached-reopening changes.
- `AIRSHIP_RENDER_MATRIX=1 Tests/check.sh rendering`: both sizes passed; this also
  reruns render-state checks, including the final rebound-anchor regression.
- `make lint` using the existing built xtask, with zero violations and no baseline
  increase. No Cargo build or Rust change was needed.

Removed paths include recursive explorer erasure, the three-second full-refresh
loop, redundant local-folder derivation in Store, whole-message attributed-markdown
cache entries, and per-event whole-document preparation on the stream reader.
Main at `6e26ce3` was merged before continuation. The client data-flow touches are
limited to presentation-history activation/reconciliation, display-only activity,
and transcript batching; main's authoritative queue and pending-policy behavior
are retained.

The macOS 26 SDK/Liquid Glass paths remain unverified on this macOS 15 host. No
installed app or live service was exercised. `docs/spec/app.md` is absent in the
checkout. Native reentrant-table and contained Ghostty configuration-write warnings
occurred during the synthetic runs; the harness does not establish their cause.
A remote file-listing API, Queue versus Steer, unread markers and visual redesign
remain out of scope.

## Explorer elastic scrolling

The explorer now uses a fixed-height `NSTableView` with reusable native file cells.
Fonts, symbols, colors, indentation, selection, hover, disclosure, multi-selection,
dragged file URLs, context menus and explorer shortcuts retain the existing design.
Only the options header is hosted SwiftUI. A row revision avoids comparing the flat
array on unchanged parent updates. Changed listings update the resident cells and
row count without an animated batch or a complete reload.

The scroll view retains one latest pending presentation during wheel gestures,
momentum, live scrolling and elastic recovery. Bounds notifications arm a single
120 ms settlement timer; there is no idle poll. Listing, selection, zoom and reveal
changes apply after settlement. Path-based anchoring then preserves the first visible
file. Explicit folder reveals retain center alignment. Transfer feedback is an
overlay, so it cannot resize the scrolling viewport during a gesture.

The rendering matrix also runs eight display-link probes: 12 and 500 entries in
nine nested folders, each with quiet input, a status-only snapshot, a real watched
file creation plus status, and a status-driven folder reveal. It posts pixel wheel
events with began/changed/ended and momentum began/changed/ended phases, starting
160 points before the bottom. The native implementation must overscroll and return;
a clamped scroll cannot pass. `AIRSHIP_RENDER_BOUNCE=1` runs just these probes.

Each probe samples main-thread CPU, display callback intervals, content height,
offset, all four content insets, row height, resident row identities/frames and
AppKit row-layout calls. Row additions/removals count mounted native row views, not
heap allocations or deallocations. Test-only method instrumentation counts AppKit
row layouts; it does not count every SwiftUI body evaluation. Missed display
callbacks are estimated from the display-link interval, not compositor captures.
The report separates active gesture/recovery costs from subsequent settled updates.
Assertions cover a 16 ms active CPU ceiling, bounded row churn, stable geometry,
bounded offset steps, successful recovery, deferred reveals and current cell labels.
The integrated explorer scroll mean must also remain at or below 16 ms.

A matched `a736e28` run measured 50.60 ms per explorer scroll step. A watched file
arrival changed the document height during the gesture and cost 87.68 ms in one
main-thread sample, missing five display deadlines. A folder reveal during the
gesture produced a 4,101-point offset step, ten content-height changes and a peak
of twenty row layouts in one frame. The old implementation fails the new guard.
On macOS 15 its posted phased events did not consistently produce elastic recovery;
these results reproduce the update/position stalls, not the founder's exact macOS 26
visual symptom. The native replacement does exercise and assert elastic recovery.

The relevant old paths are `ExplorerList`'s SwiftUI `List`,
`ExplorerListings.startNext` publishing changed rows immediately, and
`scrollToRevealedFolder` dispatching an animated scroll without a gesture fence.
The List dates to `0cd7890`; asynchronous listing delivery dates to `b20294a`;
`b128586` added the filesystem-event trigger. Animated reveals already existed in
`511629b`. This establishes the source history of the unsafe interaction, not a
bisected first bad macOS 26 build. `074aaf5` caches rows rather than rebuilding them
on every scroll. `1829d9d` only queues a follow-up scan. The viewport cache and
geometry recovery in `1fcfc02` belong to chat. There is no nested explorer scroll
view or explorer geometry/preference observer. Unchanged scans do not republish
rows; unchanged status values are isolated from cell updates. The old explicit
reveal animation and per-row hover animations are removed with the SwiftUI rows.
The transfer footer was absent in the baseline reproduction, so its resizing is
not an established cause. Lazy materialization and SwiftUI body evaluations were
not isolated from native List layout; the measurements do not assign costs to them.

Final matrix on macOS 15.7.9, main-thread milliseconds per scroll step:

| Fixture | Explorer before → after | Sidebar before → after | Chat before → after |
| --- | ---: | ---: | ---: |
| 500 entries, matched `a736e28` | 50.60 → 10.57 | 41.58 → 39.81 | 13.11 → 15.95 |
| 20,100 entries, published prior baseline | 115.19 → 9.36 | 67.45 → 42.05 | 44.01 → 10.95 |

Across both matrix sizes, the sixteen bounce probes peaked at 8.02 ms active
main-thread CPU. Content-height, row-height and inset changes were zero. At most
one native row entered, two left and one row layout ran per active frame. One display deadline
was missed during active recovery across those probes; one further deadline was
missed after settlement. Elastic excursion was 55–78 points and recovered.
The deferred file update peaked at 22.17 ms after recovery; deferred reveal peaked
at 23.06 ms. Settled updates have separate 32 ms (file/status) and 64 ms (explicit
reveal) guards. Offset steps are bounded by half the viewport: AppKit itself makes
65–90-point elastic-entry steps from a single 25-point wheel event in quiet runs.

The 500-entry fixture's chat result is slower; this lane changes no chat or sidebar
rendering. The full fixture's 800-thread status/navigation bursts
still exceed a frame budget. Bounce probes isolate the real explorer with a selected
unit's status updates and watched files; they do not establish smooth whole-window
scrolling during those large status bursts.

Validation: contained `swift build` from `app/` through `Tests/check.sh build`,
`Tests/check.sh harnesses`, `Tests/check.sh full`, and the final two-size rendering
matrix passed. No Cargo or make commands ran. Disposable homes/build products were
removed after each run. The macOS 26 compiler/SDK, Liquid Glass appearance and the
founder's exact compositor flicker still need confirmation on macOS 26.
