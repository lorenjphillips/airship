# default framework

An orchestrator owns a scope and coordinates build, review, resolve and gate lanes. Every lane
runs in a git worktree. Trusted runners fetch metadata, invoke a restricted agent turn through
`airship exec`, then push and post through `gh`; no lane requires Full Access permissions.

Tiers set effort only. Configure models through airship. Tune settings with `airship framework
settings`; replace one block with `airship framework new mine --extends default --block roles.build`.
Use `airship framework eject` to own the entire policy, or `airship framework use none` for core only.
Replace `bin/forge.py` to use a different forge. Runners checkpoint completed steps in `runner.json`.
