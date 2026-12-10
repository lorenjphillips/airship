# PR #38 resolution

The MAJOR review finding concerned explicit role bases being omitted from runner metadata for detached gates and reused builds.

Worktree resolution now retains the resolved base commit as the comparison base when no fetch was requested, before replacing the checkout base with an existing branch tip. This keeps `base: "release"` pinned for the runner while allowing a reused build to retain its unpushed commits. Fetched PR workspaces continue using their computed merge base, and default-base role workspaces continue using the freshly fetched default commit.

The regression test creates distinct default, release, and unpushed build commits. It checks serialized intent metadata, detached gate HEAD, reused build HEAD and branch, commit counts relative to release, and the unchanged caller HEAD using disposable repositories.

Validation passed: all seven focused engine worktree tests, `AIRSHIP_TEST_NO_SERVICES=1 make check` (lint, formatting, Clippy, workspace tests including soak tests, boundary checks, generated documentation, and scrub), and `git diff --check`. No failing checks or additional review findings were supplied.
