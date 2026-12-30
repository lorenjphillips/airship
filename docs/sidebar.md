# Sidebar roles (issue 42)

Orchestrators remain top-level selectable session rows. Local descendants use
the existing SessionTree hierarchy and disclosure controls. Parent references
use the stable unit ID in `owner`, whatever host prefix it carries. Rows from
services without `owner` fall back to `parent`, by name or ID on the same host only.
Orchestrators remain roots even when their metadata includes a parent.

Lanes without a known orchestrator ancestor appear in a separate "Started by you" group.
Missing parents, self-links and cycles cannot hide these lanes.
Other standalone session roles retain their existing rows. That group uses
the host-scoped `@lanes` key in ShellState.expandedParents; session groups retain
their existing host/name keys and in-memory expansion lifetime. Filtering reveals
matching rows with their ancestor context without rewriting expansion state.
Keyboard session stepping reveals the current row's group before advancing.

Orchestrators use the existing WorkingMark logo in every state, with the existing
activity palette and working/starting/refreshing animation. Lanes always use the
DesignSystem ADot, pulsing only while working. Reduce Motion keeps a static dot;
stale rows are dimmed and do not animate. Indicators retain help text, announce
role and activity, and do not own row actions. The shared disclosure component
was moved into DesignSystem to keep Sidebar.swift within the file-size limit.

The programmatic-tree mock includes stable-ID ownership, working and completed
lanes, nested children, and a remote-owned lane. The tree preview expands both
the orchestrator and the independent "Started by you" group.

## Lane ownership (issue 208)

- A live lane nests under its orchestrator even when it runs on another host; the row then names that host.
- A lane is finished once its phase is stopped or its activity is done or failed, unless it is moving. It gets no
  row and no count, also while filtering. A live lane below a finished one moves up to the nearest visible owner.
- Stop and Close are sent without `--with-lanes` first. If the service answers `confirmation_required`, a
  sheet shows its `running_lanes` count and any host that did not answer. Confirming repeats with `--with-lanes`.
- A finished lane plays one sound per status update and shows no banner. Lanes already finished when a host first
  reports after launch stay silent.
- Decision: the service has no "done" event for orchestrators, so the app derives one. It is sent only for an
  orchestrator that had running lanes, once none run and it has been idle for 60 seconds, which leaves time to read
  the last lane's report. Ordinary turns without lanes still send nothing.
- Left for later: unread markers.

## Finished lanes and history (issue 251)

- A finished lane keeps a row only while it is held, with a short reason, the full text in its tooltip and an
  attention badge. A collapsed owner carries the badge for the held lanes below it.
- Held means one of: an open decision asked by the lane, a dialog in `blocked`, a question in `result.blocked`, or a
  unit `reason` saying the workspace or branch "was kept". That is the wording the service records today. A failed
  lane's `reason` is its result summary, so the service must put the kept message there for a failed lane too.
- The Lanes group is now "Started by you", one per machine. It also takes lanes whose orchestrator is not known.
- The History badge counts closed sessions other than lanes.
- History is one native table with a disclosure row per orchestrator, open by default and ordered by the newest
  record in the group. "Started by you" is last. A closed orchestrator's own record is its group's row, also when
  another orchestrator launched it. One that is still open, or whose record is gone, gets a row without actions.
- The group comes from `owner` on the record, followed up to the nearest orchestrator through known units and
  records. Its title is the known unit's, then the record's, then `owner_title`, then "Closed orchestrator".
  Records without `owner`, written by earlier services, go under "Started by you".
- The warning reads "This also closes N running lanes" for Close and "This also stops N running lanes" for Stop.

## Interrupted lanes and results (issue 270)

- `lane.held` decides whether a stopped lane keeps its row, and its `message` is the reason shown. The older signals
  above are used only when the service sends no `lane` with a `held` object. An unknown reason reads "Needs attention".
- An `interrupted` or `close_failed` lane shows its reason with Restart and Close above its result when it is opened.
  The row menu keeps both actions.
- A history row is marked failed when `result.status` is `failed`. Without a result the exit code decides. Up to two
  questions from `result.blocked` are shown under the name, with the summary and questions in the tooltip.
- Decision: interrupted and asking lanes are named in the result message of Stop and Close, not in the confirmation
  sheet, because the service knows them only after the stop.
- Decision: frames carry the newest 20 records, so opening History reads up to 200 from each machine that answers, and
  from one that starts answering while the pane is open. Later frames replace the newest part and keep older rows. A
  frame that shares no record with the shown rows causes another read. Nothing is read before the pane is opened.

Validation covers tree ordering, depth, collapse/reopen, filtering, parent IDs,
remote ownership, role/state labels, logo choice and reduced-motion pulse policy.
No GUI or preview tests are run on contributor machines.

Validation results: `make check-app` and the contained headless build
(`AIRSHIP_TEST_NO_SERVICES=1 ./app/Tests/check.sh build`) passed. The first
`make check` run failed the unrelated live-state watcher latency assertion
(push arrived after 921 ms); its focused retry passed. The complete rerun with
`AIRSHIP_TEST_NO_SERVICES=1 RUST_TEST_THREADS=1 make check` passed, including lint,
formatting, clippy, workspace tests, boundaries, generated docs and scrubbing.
No blocking decisions remain.

## Host freshness (P06)

Cached rows remain visible during startup and reconnect. Their saved times describe
the last report. Each machine stays stale and read-only until it supplies a healthy
status snapshot with a unit list in the current watch. An empty list is valid.
Heartbeats can renew an existing report. Inventory reads, heartbeats alone and
reports from other machines cannot confirm a machine.

A disconnect, resync or replacement watch clears confirmations and timestamp
ordering for all machines, even when the watch interval stays the same. A host
error revokes only that machine's confirmation. Diagnostics remain available.
Queued answers wait for a confirmed destination before delivery.
