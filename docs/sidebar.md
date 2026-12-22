# Sidebar roles (issue 42)

Orchestrators remain top-level selectable session rows. Local descendants use
the existing SessionTree hierarchy and disclosure controls. Parent references
use the stable unit ID in `owner`, whatever host prefix it carries. Rows from
services without `owner` fall back to `parent`, by name or ID on the same host only.
Orchestrators remain roots even when their metadata includes a parent.

Lanes without a known orchestrator ancestor appear in a separate Lanes group.
Missing parents, self-links and cycles cannot hide these lanes.
Other standalone session roles retain their existing rows. The Lanes group uses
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
the orchestrator and the independent Lanes group.

## Lane ownership (issue 208)

- A live lane nests under its orchestrator even when it runs on another host; the row then names that host.
- A lane is finished once its phase is stopped or its activity is done or failed, unless it is moving. It never
  gets a row, also while filtering. A live lane below a finished one moves up to the nearest visible owner.
- The owner's row shows one total, such as "3 lanes": running, finished, and those the service left out of the
  frame. Its tooltip splits running from finished. Clicking it lists the finished lanes in a native menu that opens
  them. Finished lanes with no known orchestrator are counted on the Lanes header.
- Stop and Close are sent without `--with-lanes` first. If the service answers `confirmation_required`, a
  sheet shows its `running_lanes` count and any host that did not answer. Confirming repeats with `--with-lanes`.
- A finished lane plays one sound per status update and shows no banner. Lanes already finished when a host first
  reports after launch stay silent.
- Decision: the service has no "done" event for orchestrators, so the app derives one. It is sent only for an
  orchestrator that had running lanes, once none run and it has been idle for 60 seconds, which leaves time to read
  the last lane's report. Ordinary turns without lanes still send nothing.
- Left for later: undo for settling, and unread markers.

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
