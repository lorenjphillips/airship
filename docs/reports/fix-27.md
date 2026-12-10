# 27: resolver workspace provisioning

Review and resolve role hooks return a `cwd` workspace request. The service previously rejected
all such results before launch and only planned worktrees for `start`, excluding `lane`.

The service now carries the validated request through role resolution and plans it after caller
and policy revalidation. The existing engine worktree intent owns provisioning, launch directory,
identity checks and restart validation. Runner metadata receives the workspace path, branch and
pinned commit; PR branch and base variables remain available to the prompt.

Decisions:

- Accept resolver `cwd` objects containing `base`, `branch`, `detach` and `fetch`; reject other
  fields and malformed values. An omitted `detach` inherits the role setting, so the default
  review role stays detached. Null or missing `cwd` preserves existing behavior.
- Fetch at most one fully qualified source ref from `origin`, into a private per-workspace ref.
  Destination refspecs, wildcards and options are rejected. Resolve `FETCH_HEAD` to that fetched
  commit, remove the private ref after pinning, and leave shared `FETCH_HEAD` unchanged.
- Provision review checkouts detached and resolve checkouts on the requested PR branch. Reuse
  an existing branch only if it matches the fetched commit. Refuse divergence and concurrent
  checkout instead of resetting a branch or taking over another workspace. Restart validates
  the existing owned checkout and does not fetch again.
- Keep the slice limited to resolver-requested workspaces. General role workspace templates,
  affinity placement and arbitrary existing-worktree reuse are outside this change.

Validation uses disposable local repositories, private service sockets and synthetic runtime
and forge commands. Tests cover detached review, branch creation/reuse, concurrent checkout,
branch divergence, restart, invalid refspecs, failed fetch, preserved caller checkout and runner
metadata. No live units are launched, stopped or changed by these tests.

Validation results: `AIRSHIP_TEST_NO_SERVICES=1 make check < /dev/null` passed, including the
workspace tests, full test suite, soak tests, formatting, Clippy, boundary checks, generated docs
and source scrub. Final-scope verification also passed `make lint`, workspace/all-target Clippy
and all four `live_state` tests. An earlier full-gate attempt timed out in the existing live-state
watcher test; it passed on the full rerun and the final focused rerun. No blockers remain.
