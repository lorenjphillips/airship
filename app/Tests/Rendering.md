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

## Terminal visibility, clipboard and reconnects (UI47, UI48, UI50)

The Mac client sends visibility changes to `AppTerminalView.setSurfaceVisible`
in libghostty-spm 1.6.20260922. A detached, hidden, covered or minimized view
keeps its session. Ghostty stops drawing and requests a display tick on reveal.
Window focus controls clipboard routing independently. Only the terminal that
is first responder in the event's key window handles Command-C and Command-V.
The monitor passes through events during marked-text composition.

The retry clock starts when the attach ends. Backoff and the two-second feed
recheck share one deadline. A current, live and settled unit matching the same
process needs no recheck. A replacement launch gets its own startup gate.
The minimum age and startup dialog limits apply even to manual reconnects.

| Same ready process | Previous scheduled wait | New scheduled wait |
| --- | ---: | ---: |
| First retry | 2.3 s | 0.3 s |
| Second retry | 4 s | 2 s |
| Third retry | 8 s | 6 s |
| Manual reconnect | 2 s | 0 s |

These are policy intervals excluding scheduling, process launch and drawing.
`TerminalGateHarness` checks the boundaries with a fixed clock. Its synthetic
window cases cover visibility transitions and shortcut routing
among a main terminal, two detached shells and a settings field.

GPU submissions and first-frame freshness still need a display run. With an
in-memory session emitting numbered lines, count the terminal's Metal submissions
while fully covered and minimized after in-flight frames drain. Stop output
before revealing the window and check the first displayed frame for the final
line without sending another input event.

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
revisions and uncached threads start empty. An unavailable transcript preserves
known rows. A successful empty tail clears them when following the latest turn. Invalid or mismatched protocol records still follow the existing explicit
recovery policy. Queue and send-policy data flow remains authoritative and unchanged.

Local explorer scans and watcher setup run off the main actor. Up to 128 directory
notification sources coalesce changed paths over 50 ms; only paths without a watcher
use a 30-second fallback, at most 32 paths per tick. Collapsed paths and closed
inspectors release watchers. Closing retains valid cached rows; reopening fences
late results with fresh scan tokens and refreshes those rows in place. An event
during an in-flight scan queues one bounded follow-up scan. Remote hosts show an unavailable-folder message and
never render local listings. A remote listing API is intentionally absent.

`RenderStateHarness` covers cache identity, eviction, unavailable transcripts and transient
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

## Session selection and first transcript paint

Measured on this M4 with macOS 15.7.9, Swift 6.1.2 and SDK 15.5, debug builds.
The matched baseline is `11ed178`. These runs use disposable synthetic conversations,
not the installed CLI or real runtime homes. The previously reported 30 ms CLI read
was not remeasured against a real conversation. The synthetic 94 KB page reached
parsing in 5–6 ms after process startup, confirming that small local pipe reads are
not the dominant cost here.

`SwitchRendering.swift` drives the sidebar's `ShellState.activate` selection route
with a four-thread `SidebarView` and `UnitWorkspace` mounted in a native split view. A separate
synthetic executable serves pre-encoded transcript pages through the production
`Transcript` follower. Each source conversation has 200 events. The tool-heavy
source has 134 collapsed tools, each with 500 output lines and 500 diff lines;
its complete page is 3,323,252 bytes. A 350 ms delayed response represents a slow
host without contacting one. The warm probe holds that response while checking the
cached frame, then checks row identities and a less-than-one-point offset change
when the response arrives. The smaller cold page also has to load 100 older events
through its cursor while retaining its last row.

Run just these probes with:

```sh
AIRSHIP_RENDER_SWITCH=1 ./app/Tests/check.sh rendering
```

The normal rendering matrix includes them as well. Test-only source instrumentation
records activation, follower launch, process startup, complete page bytes, decoding,
preparation, delivery and main-thread application. No timing hooks ship in the app.
A display-link callback forces pending native layout/display and checks nonempty
visible transcript glyphs for the selected conversation. First paint means the
first such display callback, not a compositor capture or a measurement of photons
on screen. The layout interval includes run-loop/display scheduling after model
application. Warm paint precedes the fresh page, so its refresh stages are separate
from its selection-to-paint total.

The baseline already restored its memory cache synchronously in Store (up to eight
inactive conversations plus the active history). It passed the first-frame warm guard on macOS 15; a late cache activation
was not reproduced here. Activation now precedes publishing the selected target,
and `open()` no longer activates history from the SwiftUI task. Cold activation
also establishes waiting state immediately, avoiding the empty-conversation welcome
message before the task starts. While waiting, the selected conversation title is
visible immediately; the loading label appears only after 150 ms and is cancelled
when content arrives. Fast loads do not flash that label.

The large-page bottleneck was repeated newline scanning: each incoming chunk made
`consume` scan the entire accumulated page again. On both baseline matrix runs,
about 2,070 ms elapsed before the 3.3 MB page reached parsing. The reader now scans
only newly appended bytes, retaining the existing record limits, cancellation and
ordering. Initial pages bypass the 16 ms live-event batching delay. Cold followers
request the most recent 20 events; warm followers request their cached window size,
bounded between 20 and 200. Preparation remains on the reader queue. Existing opaque
cursor pagination supplies older messages on demand. No persisted transcript cache,
hover prefetch, additional follower or automatic replay was added.

The matched rendering matrix retained its 3,000-event scroll fixture, 800 sidebar
threads and both explorer sizes. Main-thread milliseconds per posted scroll event:

| Fixture | Chat before → after | Sidebar before → after | Explorer before → after |
| --- | ---: | ---: | ---: |
| 500 explorer entries | 15.47 → 14.93 | 40.66 → 38.20 | 11.27 → 10.54 |
| 20,100 explorer entries | 10.64 → 10.68 | 42.53 → 39.88 | 9.21 → 8.50 |

Both patched matrix sizes passed all viewport and elastic-scrolling guards (178 and
602 samples). These are individual matched runs, not statistically significant
claims of scroll acceleration; no scrolling implementation changed. The initial
pane-only switch probes in those runs measured 54–59 → 44–58 ms for a cold normal
page and 2,163–2,174 → 71–75 ms for the tool-heavy source. The baseline failed the
new 100 ms cold-paint guard in both sizes. Warm content was present on the first
sampled display callback both before and after.

The matched sidebar-route probe measured the following wall-clock milliseconds.
The warm refresh was deliberately held for 350 ms in both versions. Its cached
layout interval is selection-to-paint minus activation; refresh stages do not add
to that paint total. Cold and tool totals include every listed stage.

| Phase | Cold before → after | Warm before → after | Tool-heavy before → after |
| --- | ---: | ---: | ---: |
| Activation | 0.79 → 0.39 | 0.94 → 0.56 | 0.62 → 0.25 |
| SwiftUI task / launch scheduling | 29.24 → 27.46 | 38.82 → 41.64 | 24.50 → 14.48 |
| Process startup | 0.84 → 0.59 | 0.61 → 0.50 | 0.76 → 0.56 |
| Complete page bytes / framing | 6.97 → 3.42 | 373.79 → 365.09 | 2032.26 → 5.65 |
| Decode | 1.00 → 0.11 | 2.86 → 1.90 | 13.29 → 1.53 |
| Preparation on reader queue | 11.16 → 0.89 | 21.86 → 18.00 | 8.99 → 0.94 |
| Delivery wait | 17.75 → 0.07 | 19.59 → 0.16 | 20.71 → 0.08 |
| Main-thread application | 4.15 → 0.07 | 0.71 → 0.42 | 18.75 → 1.85 |
| First layout / display scheduling | 11.73 → 7.42 | 38.47 → 41.37 | 21.79 → 27.22 |
| Selection → first transcript paint | 83.63 → 40.43 | 39.41 → 41.93 | 2141.67 → 52.55 |

The cold response shrank from 94,194 to 9,534 bytes, excluding the newline; the
tool-heavy response shrank from 3,323,251 to 346,905 bytes. The warm test paged in
older history before leaving, so it retained and refreshed 120 prepared rows after
the change, versus 200 before. Both warm probes had visible target glyphs on the
first display callback, retained row identities and passed the scroll-position
check. This does not establish a warm latency improvement; the baseline already
passed on macOS 15.

A separate patched reader probe requested the complete 200-event, 3.3 MB tool page:
bytes/framing took 42.57 ms versus 2,032.26 ms in the baseline sidebar probe. That
isolates the framing improvement from the smaller initial request. The guard allows
150 ms for this full-page read. The simulated slow-host transcript painted at
484.92 → 407.13 ms; the patched placeholder and delayed loading-label checks passed.
The baseline failed the cold tool-paint guard and the new placeholder checks.
`RenderStateHarness` additionally observes selection publication and requires the
cached history to have activated already, directly guarding the old Store ordering.

The final matrix, with the sidebar-route probes and three refresh frames checked,
passed both sizes. Cold normal paint was 53.10/57.82 ms, tool-heavy paint was
58.89/78.42 ms and warm paint was 42.38/41.10 ms. Both full-page framing probes
passed at 43.72/42.27 ms. The scroll table above uses this final run. All six scroll
means remain below the previously published explorer-lane results; full-size chat
is 0.04 ms above this lane's matched baseline, within the observed run variation.
An intervening run during another build failed the existing explorer guard at
17.74 ms and measured sidebar scrolling at 92.02 ms. Its switch checks passed.
That report was retained before deleting its disposable build; the final repeat after that build finished passed the unchanged guards.

Validation completed through contained Swift builds and `Tests/check.sh rendering`:
the matched baseline matrix, sidebar-only baseline and patched probes, and the final
two-size matrix. The final matrix includes the new selection-publication check,
first-frame warm visibility, three refresh frames, cursor pagination, delayed remote
placeholder and full-page framing checks. `git diff --check` passed. No Cargo or
make commands ran.

`Tests/check.sh full` was started but interrupted when shared free disk space fell
below the requested 5 GB floor. Its disposable build was removed immediately; free
space continued falling and later recovered only to about 4.8 GiB. No remaining
build directories from this task were found. The full suite did not finish, and
`Tests/check.sh harnesses` was not run. The rendering matrix did finish before this
disk constraint; the interrupted full build is not a test pass or a code failure.
Only small timing reports were retained outside the checkout.

SDK 15.5 compilation and macOS 15 rendering were exercised. SDK 26 and a Swift 6.2+
toolchain are not installed here, so SDK 26 compilation, Liquid Glass appearance
and the reported macOS 26 compositor symptom remain unverified. The change adds no
SDK-26-only APIs. Live SSH latency, real runtime transcripts and installed-app
behavior were not exercised; the slow-host probe is a contained delay fixture.

## Embedded file viewer v1

The explorer opens files in Airship through a host-qualified document store. A
single preview can be kept open, closed, or reopened. Wide windows use explicit
equal-width Session and Files panes; compact windows retain a visible Session /
Files switch and move secondary session details into overflow when constrained. Only the active renderer is mounted.
Hidden session surfaces stop transcript and lane reads without changing terminal
attachment identity. Drops remain attached to the session surface.

Local reads use two admitted background workers, a three-second foreground
deadline, descriptor type validation and before/after revision checks. A timed-out
system call keeps its worker slot until it returns. Remote locations return an
explicit unavailable state and cannot fall back to a local path, including when a
previous local-host ID is stale. No Rust or protocol addition ships in this lane.

The document repository retains at most 32 pages and 8 MiB of accounted data.
Text uses 64 KiB byte pages with native selectable scrolling, page-scoped find,
wrap and byte navigation. UTF-8 and BOM UTF-16 page boundaries are aligned without
replacement characters. Source tokens and Markdown parsing run on background
workers. Markdown has rendered/raw modes; complete rendered documents are limited
to 64 KiB. Images are downsampled to at most 2048 pixels on their longest side.
PDF uses a read-only document with page/zoom controls and asynchronous native find,
limited to 8 MiB and 100 pages. Binary, empty, missing, remote and oversized media
have explicit states. External open, Finder, Copy Path and Add Path to Composer
are explicit actions; Add Path never sends a message.

Viewer and explorer subscriptions share a broker with at most 128 admitted paths,
128 descriptors and 128 fallback paths when every installation fails. Visible
document watches have priority; dirty-path delivery keeps Explorer refresh selective.
Watch setup admits two physical opens outside the state mutex. Explorer limits
expanded directories to 126 and traversal, retained entries and published rows to
32,768, with visible overflow recovery. File and parent events handle atomic saves;
a selected page stays at its captured revision. Events mark the displayed revision
stale immediately and cannot postpone a queued refresh. Busy files stop automatic
reload after the changed-revision retry budget and offer Refresh.
Pinned tab metadata uses validated, bounded, asynchronous restoration. The model
harness includes startup activation racing restoration, preview churn, close/reopen,
host refusal, FIFO refusal, Unicode boundaries, selection freeze and cache limits.

### Measured gates

M4, macOS 15.7.9, Swift 6.1.2, SDK 15.5, contained debug builds. All data is synthetic.
The filesystem cache is warm; document identities are new to the viewer cache.
The first-draw probe closes and unmounts the old renderer before each of 100 opens
of a 200 KiB source file. Timing starts at the open action and ends after the native
text view draws nonempty visible text. It does not measure compositor presentation.

| Probe | 500-entry matrix | 20,100-entry matrix | Guard |
| --- | ---: | ---: | --- |
| First native draw p50 / p95 / maximum | 23.24 / 26.97 / 52.90 ms | 23.46 / 26.55 / 55.40 ms | p95 <50 ms |
| Source frame CPU p99 / maximum | 1.00 / 4.04 ms | 0.97 / 1.75 ms | p99 <16 ms, max <32 ms |
| Log frame CPU p99 / maximum | 1.17 / 4.13 ms | 1.26 / 3.43 ms | p99 <16 ms, max <32 ms |
| Missed display callbacks, source / log | 0 / 0 | 0 / 0 | Reported separately |
| Atomic-save write to refreshed content | 197.56 ms | 200.65 ms | <250 ms |
| Incremental process footprint | 80.66 MiB | 78.89 MiB | <192 MiB |
| Viewer idle CPU over three seconds | 0.03217 s | 0.02849 s | Reported separately |
| Viewer idle footprint growth | -0.047 MiB | -0.047 MiB | Reported separately |
| Retained raw page for the huge file | 65,536 bytes | 65,536 bytes | <=65,536 bytes |
| Cache after 40 distinct large-file pages | 4,194,304 bytes | 4,194,304 bytes | <=8 MiB |

Each source/log scroll probe runs for 3600 display callbacks, approximately 60
seconds, and asserts viewport movement: 14,400 callbacks across both configurations.
CPU samples cover synchronous native scroll, layout and draw work in each callback;
they are not compositor frame durations or every deferred observation update. First
draw maxima are reported separately from the percentile guard. Reload is one atomic
save per configuration, not a percentile distribution. A separate uninterrupted
writer assertion reaches the stable busy notice. Viewer idle is measured with the
viewer mounted after refresh; three seconds does not establish a long-term slope.
Footprint is an incremental fixture delta, not peak allocation or a leak slope.
The page and cache numbers come from the shared model harness.

Both matrix configurations passed, with 178 and 602 viewport samples and no baseline
mode or relaxed guards. The first open asserts valid, nonoverlapping Session and
Files native frames before resizing. The matrix exercises both appearances and
Inspector states at 140% zoom. At 700 × 440, native text viewports are 439 × 202
points without Inspector and 238 × 202 with it, above the 200-point height guard;
at 1200 × 760 they are 939 × 531 and 738 × 531. Essential navigation and counts stay
on one line. Keyboard Open dismisses the narrow Inspector; mouse preview preserves
it. Native regressions also cover fallback focus, outside-composer ownership,
non-replayed focus, immediate scroll restoration, find selection retention, and
Go field-editor ownership with Escape dismissing only its popover. Final file close
restores the session responder.

Validation:

- Contained `swift build` through `app/Tests/check.sh build` passed on SDK 15.5.
- `app/Tests/check.sh harnesses` passed, including 75 viewer model checks, explorer
  watcher checks and 939 shortcut catalog checks.
- `app/Tests/check.sh full` passed, including 26 viewer integration checks, 117
  app-data checks, 68 transcript recovery checks and 674 conversation lifecycle
  checks, plus the existing attachment, draft and reliability suites.
- `AIRSHIP_RENDER_MATRIX=1 app/Tests/check.sh rendering` passed both configurations.
- `AIRSHIP_RENDER_VIEWER=1 app/Tests/check.sh rendering` passed the focused native
  checks with `AIRSHIP_VIEWER_SHOTS_ONLY=1`; the final matrix supplies the sustained
  timing/scroll probes. The shots-only mode skips the first-draw and scroll loops.
- `make check` passed Rust tests, boundary lint, generated docs and tree scrubbing.
- `make lint` passed with zero violations and no baseline increase.

The lane's `shots/` directory contains 29 refreshed captures: code, rendered Markdown,
image, PDF, huge-file, narrow, empty, binary, missing and remote states in both
appearances, maximum-zoom Inspector states at both widths, and a continuous writer. `AIRSHIP_CHECK_ARTIFACTS` exports these
small artifacts after the sandbox exits; successful checks remove their disposable
homes and builds. The screenshot fixture uses a synthetic transcript provider,
never live threads or another application's data. PDFKit draws into layers omitted
by AppKit's bitmap-cache capture, so PDF screenshots use ScreenCaptureKit's
current-process shareable content and select only the harness window. The native
PDF screenshot was visually verified; a separate provider check validates its
page pixels and oversized-document fallback.

Remote reading/listing, editing, whole-file find and cross-page selection, selection
insertion, inferred transcript links, virtual hex, external editor selection and
remote exports are deferred. Copy and find operate on the displayed text page;
this is explicit in the UI and accessibility description. The split ratio is fixed;
tabs, byte/scroll positions, wrap, renderer preference and maximize intent are
persisted. Memory anchors update immediately; only persistence is delayed.

The original viewer audit did not verify the macOS 26 compiler/SDK or Liquid
Glass appearance on this macOS 15 host. The title follow-up below verifies SDK 26
compilation. No SDK-26-only API was added. Manual VoiceOver reading order, actual
compositor hitch tracing, blocked/cold-volume latency, Reduce Motion interaction,
terminal-cache eviction, adversarial PDF framework allocation and long-duration
viewer idle/pressure behavior remain unverified. Dense 64 KiB Markdown and wrapped
single-line publication were not separately benchmarked. The bounded
cache counter is not a claim that PDFKit's internal allocations have a hard cap.

The title follow-up passed the contained rendering matrix on SDK 15.5: 178 small
and 602 large viewport samples, both with empty failure lists. Ten title captures
were inspected in both appearances: wide and narrow sidebar rows, long-title
truncation, Rename, History and Search. The fixture includes duplicate titles and
an untitled legacy unit. Its transcript session matches the selected unit, and the
harness requires a readable conversation before capturing sidebar rows.

The loading-hint probe now instruments `ChatWaiting.swift`, where the delayed state
lives, and verifies each replacement before building. Historical-selection checks
cover both anchored transcript hits and title-only hits without an event anchor.

Contained `swift build` passed with Swift 6.1.2 / SDK 15.5 and Swift 6.4.2 / SDK
26.5. The native harness group and full app harness passed, including 32 historical
selection and 674 conversation lifecycle checks. SDK 26 rendering remains
unverified; the captures and rendering measurements use SDK 15.5.

`Tests/check.sh harnesses` includes four status and watch compatibility cases with
absent, null, present and unknown title metadata.

## Cold-start cache restoration (P08)

The Mac store starts independent background reads for the launch catalog and
the inventory with its host files. Window creation and live reads can proceed
while either read is outstanding. The store publishes eligible host rows in one
main-actor pass. Their saved dates are display information. Only a live host
frame can confirm a cached row, even when the live contents are identical.

The first launch shares the reads started at initialization. A later launch,
feed restart, resync, CLI replacement, wake or shutdown invalidates pending
restoration. A live inventory, including an empty one, takes precedence over
disk. A removed and re-added ID cannot reclaim its old rows during that read.
Cached frames must match the host ID and the inventory's local or SSH destination.
Live reports, errors and beats take precedence for their respective hosts.
The catalog respects the live host list and yields to a refresh, account read
or explicit edit even if the new result is empty. Mock stores skip disk caches.
An explicit snapshot directory isolates host reads from the default app caches.

`AppDataHarness` holds the final host file while startup and a live report
complete, then checks the combined rows and mutation eligibility. Its launch
timings separate store initialization from elapsed time to cached rows.
`LaunchHarness` holds the catalog during an inventory change and a live refresh.
These are synthetic ordering checks. First-window presentation needs a separate
display measurement. No runtime timings were collected in the parse-only pass.
