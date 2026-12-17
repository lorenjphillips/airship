# default framework

An orchestrator owns a scope and coordinates build, review, resolve and gate lanes. Every lane
runs in a git worktree. Trusted runners fetch metadata, invoke a restricted agent turn through
`airship exec`, then push and post through `gh`; no lane requires Full Access permissions.

After a build, review, resolve or gate produces a result, the runner removes the managed
worktree’s root Rust `target/` before reporting completion, including on failure or blockage.
Cleanup verifies the canonical worktree path and its device and inode against the runner’s
working directory. It skips symlinked targets and any target with tracked files, regardless
of case. The walk never follows links and stops at device boundaries, 64 directory levels
or one million entries. Linux also rejects same-device bind mounts with `openat2`.
A cleanup error warns and preserves the lane result.

Use `airship lane reap <name>` to archive one finished lane or omit the name to archive
all eligible lanes on the selected host. Reap selects by name and closes by immutable ID.

Tiers set effort only. Configure models through airship. Tune settings with `airship framework
settings`; replace one block with `airship framework new mine --extends default --block roles.build`.
Use `airship framework eject` to own the entire policy, or `airship framework use none` for core only.
Replace the forge helper to use a different forge. Runners checkpoint completed steps in `runner.json`.

When a build PR's owner label is missing, the forge helper creates it with `gh label create`
and retries the PR step (an already-existing label is harmless). If label creation fails,
the PR opens without that label, with a note in its body and an `owner label missing`
warning chip in the lane result. Other PR errors still fail the step. Rerunning after a
PR failure reuses completed fetch, agent, commit and push checkpoints and retries only
the PR step; a completed PR checkpoint also retains any label warning.
