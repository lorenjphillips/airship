# Rendering regression harness

Run on an authorized Mac with a display, from the repository root:

```sh
mkdir -p .renders/checks
TMPDIR="$PWD/.renders/checks" ./app/Tests/check.sh rendering
```

The runner builds the production views in a disposable application with synthetic
CLI responses and directory listings. Its sandbox denies network access, service
management and writes outside its disposable directory. It needs no installed CLI.
Successful runs print a JSON timing report; failed runs retain their scratch
directory and `rendering.json`. No screenshots or real conversations are used.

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
`TranscriptHarness.rowInvalidation` checks these dependencies directly. No changes
were made to text-view sizing or follow-stream data flow.

## Comparable measurements

M4, macOS 15.7.9, Swift 6.1.2, debug builds; 3,000 events, 800 threads and 500 explorer
entries, with the same quick harness. Values are mean main-thread milliseconds.

| Operation | Original | Updated |
| --- | ---: | ---: |
| Stream delta | 32.75 | 12.39 |
| Chat scroll event | 10.91 | 10.48 |
| Sidebar scroll event | 32.73 | 17.93 |
| Explorer scroll event | 29.35 | 20.93 |
| Chat-only status update | 15.79 | 13.99 |
| Navigation-only status update | 2467.47 | 487.51 |
| Resize at transcript bottom | 404.86 | 41.93 |

The updated quick run passed 118 viewport samples. Idle CPU was 0.016 seconds over
three seconds, with a 102.6 MiB footprint and no measured growth. Navigation updates
at 800 threads still exceed a frame budget; these results do not establish smooth
60 Hz scrolling at every tree size. The macOS 26 SDK and Liquid Glass paths require
separate validation. Native AppKit reentrant-table warnings occur both before and
after the change; this harness does not establish their cause.
