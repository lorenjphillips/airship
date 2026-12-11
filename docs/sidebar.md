# Sidebar roles (issue 42)

Orchestrators remain top-level selectable session rows. Local descendants use
the existing SessionTree hierarchy and disclosure controls. Parent references
resolve by name or stable unit ID, including a matching host prefix. A remote
host prefix never binds to a local unit with the same name or ID. Orchestrators
remain roots even when their metadata includes a parent.

Lanes without a local orchestrator ancestor appear in a separate Lanes group.
Missing parents, remote parents, self-links and cycles cannot hide these lanes.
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
