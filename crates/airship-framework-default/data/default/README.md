# default framework

An orchestrator owns a scope and coordinates build, review, resolve and gate lanes. Every lane
runs in a git worktree. Trusted runners fetch metadata, invoke a restricted agent turn through
`airship exec`, then push and post through `gh`; no lane requires Full Access permissions.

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
