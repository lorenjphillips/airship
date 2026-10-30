---
name: airship
description: Coordinate managed agent units with Airship commands, verified caller capabilities, and operator decisions.
---

# Airship

Airship manages agent units on configured hosts.

Use `airship whoami --json` to inspect your verified caller and capabilities.
Use `airship send` for managed input. Only the operator answers decisions.
Never forge a decision answer or infer authority from environment variables.

- airship migrate check: Inspect offline migration prerequisites and blockers
- airship migrate status: Read the offline migration phase and rollback boundary
- airship service status: Read offline host service liveness
- airship operation show: Inspect a stored operation within the verified principal scope
- airship operation ls: List stored operations within the verified principal scope
- airship guide: Agent-facing guide to airship, rendered for the caller
- airship commands: The command catalog (machine-readable with --json)
- airship unit-commands: Commands and skills available to a unit on its host
- airship help: Help for one command
- airship schema: JSON Schemas for envelopes and outputs
- airship whoami: Who is calling, and what that caller may do
- airship version: Version, schema and API levels of this host
- airship doctor: Check this host (and the mesh) for problems
- airship tour: Throwaway walkthrough and live smoke test
- airship host setup-prompt: Render a self-contained agent brief for connecting a machine
- airship host propose: Check a connection and request operator approval to add it
- airship host ls: List hosts (config only, no ssh)
- airship host show: One host: config, permissions, affected units, audit tail
- airship host check: Reachability, Python, tmux, runtimes, scheduler, version skew
- airship host permissions: Permission mode of every host
- airship config get: Read config (one key, or all)
- airship config validate: Validate config.json
- airship repo ls: Repos and whether their .airship executables may run here
- airship server status: The managed tmux server
- airship server ensure: Start the managed tmux server if needed
- airship runtimes ls: Installed runtimes, versions, logins and capabilities
- airship runtimes sign-in-status: Check native sign-in and the current attempt on a host
- airship models ls: Model roster per runtime per host
- airship models defaults: Effective model, effort and ctx limit per runtime × role
- airship providers ls: Configured providers and host key availability
- airship providers models: List manual and fetched provider models
- airship _provider-exec: Execute the unit saved provider launch
- airship tiers ls: The framework's tiers with resolved models
- airship role ls: The framework's roles
- airship framework ls: Available frameworks
- airship framework show: A framework's README, blocks and provenance
- airship framework describe: Roles, tiers, settings and ticks (the app and guide feed)
- airship framework diff: Changes against the parent or the ejected-from framework
- airship framework validate: Validate a framework
- airship usage: Local plan limits and retained session token spend
- airship status: Full view of every host
- airship ls: Flat unit list across hosts
- airship show: One unit in full, including observed exit status
- airship peek: The tail of a unit's screen
- airship transcript: Structured conversation events for a unit
- airship search: Search retained conversation history, newest first
- airship wait: Block until a unit reaches a condition
- airship history ls: Closed sessions, newest first
- airship decisions ls: The decisions inbox
- airship decisions get: One decision (with --wait: poll until answered)
- airship start: Start a managed unit in its own tmux session (default host: local; use --host auto for placement)
- airship adopt: Bring a hand-started Claude or Codex pane under management
- airship release: Undo an in-place adopt (nothing is killed)
- airship send: Type a message into a unit through the ready gate
- airship interrupt: Interrupt the current turn, keeping the session
- airship queue ls: List pending and recently delivered messages
- airship queue cancel: Cancel queued messages at a known revision
- airship queue edit: Edit queued messages at a known revision
- airship queue reorder: Reorder queued messages at a known revision
- airship upload: Copy local files to a host and print their paths there
- airship stop: Kill a unit's process tree (the unit stays; restart resumes it)
- airship restart: Respawn a unit on the same session id
- airship refresh: Request a context refresh now
- airship close: Archive a unit to history and remove it
- airship rename: Rename a unit
- airship auto: Turn tick nudges and restarts on or off for a unit
- airship set: Change model, effort or ctx limit of a running unit
- airship history resume: Start a new unit on an archived session
- airship history forget: Delete a history record
- airship reap: Close finished oneshot units and dead agent panes into history
- airship lane: Start a framework role as a lane
- airship lane run: Run a plain command as a oneshot lane
- airship lane ls: List lanes (= ls --role lane)
- airship lane stop: Stop a lane (= stop)
- airship lane reap: Reap finished lanes (= reap --role lane)
- airship ask: File a decision for the operator
- airship move: Move a running unit to another host
- airship move check: Read-only move preflight
- airship move ls: Active, attention and recent moves
- airship move show: One move: records, report, events, recovery commands
- airship move wait: Follow a move until terminal; exits with its terminal code
- airship move resume: Continue or finish a move (idempotent)
- airship move cancel: Cancel a move before freeze
- airship hook: Runtime hook or statusline entry (native stdin and stdout)
- airship tick: One health tick
- airship _clear: Clear watcher for one unit
- airship _finish: Record a oneshot unit's finish
- airship _rehydrate: Rebuild dependencies in a workspace
- airship _upload: Extract an upload tar stream from stdin into uploads/
- airship _move check-source: Move host op: check-source
- airship _move check-dest: Move host op: check-dest
- airship _move reserve: Move host op: reserve
- airship _move export: Move host op: export
- airship _move send: Move host op: send
- airship _move recv: Move host op: recv
- airship _move prepare: Move host op: prepare
- airship _move fence: Move host op: fence
- airship _move commit: Move host op: commit
- airship _move release: Move host op: release
- airship _move finalize: Move host op: finalize
- airship _move abort: Move host op: abort
- airship _move rollback: Move host op: rollback
- airship _move cancel: Move host op: cancel
- airship _move show: Move host op: show
- airship _move units: Move host op: units
- airship _move gc: Move host op: gc
- airship _stub-tui: The scripted fake TUI (stub runtime; --emulate for test fakes)

Inspect `airship commands --json` and `airship help` for command contracts.
