# airship CLI

Generated from `crates/airship-protocol/src/catalog_data.rs`. Regenerate with `cargo xtask docs --write`; verify with `cargo xtask docs --check`.

Every command accepts `--json`. Commands never prompt; `attach` is interactive. JSON output follows [protocol.md](protocol.md).

## Global flags

| Argument | Required | Meaning |
|---|---|---|
| `--json` | false | JSON envelope on stdout |
| `--host` | false | where to run: a host id, auto (placement) or all (fan-out) |
| `--dry-run` | false | validate and plan; change nothing (write commands) |
| `-q, --quiet` | false | text mode: only the essential line |
| `-v, --verbose` | false | text mode: include passing checks, sources and timings |
| `-V, --version` | false | print the version and exit (alias of `airship version`) |

## checkpoint ls

List retained work-only recovery checkpoints

Agent safe: false. Operator only: true. Internal: false. Output schema: checkpoint.

| Argument | Required | Meaning |
|---|---|---|
| `--operator` | false | explicit operator authority |

## checkpoint capture

Capture a bounded work-only Git checkpoint

Agent safe: false. Operator only: true. Internal: false. Output schema: checkpoint.

| Argument | Required | Meaning |
|---|---|---|
| `--operator` | false | explicit operator authority |
| `target` | true | Local unit whose Git workspace is captured |

## checkpoint sync

Pull retained checkpoints over the authenticated service bridge

Agent safe: false. Operator only: true. Internal: false. Output schema: checkpoint.

| Argument | Required | Meaning |
|---|---|---|
| `--operator` | false | explicit operator authority |
| `source` | true | Enrolled source host to pull retained checkpoints from |

## checkpoint restore

Restore work into a fresh directory without launching a session

Agent safe: false. Operator only: true. Internal: false. Output schema: checkpoint.

| Argument | Required | Meaning |
|---|---|---|
| `--operator` | false | explicit operator authority |
| `id` | true | Retained checkpoint identity |
| `destination` | true | Absolute fresh workspace destination; never overwritten |

## _checkpoint export

Export checkpoint inventory or a bounded artifact chunk

Agent safe: false. Operator only: true. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | Checkpoint identity |
| `--file` | false | Artifact index for bounded chunk export |
| `--offset` | false | Artifact byte offset |

## migrate check

Inspect offline migration prerequisites and blockers

Agent safe: true. Operator only: false. Internal: false. Output schema: migrate-check.

| Argument | Required | Meaning |
|---|---|---|

## migrate apply

Import an offline legacy home and accept the native generation

Agent safe: false. Operator only: true. Internal: false. Output schema: migrate-apply.

| Argument | Required | Meaning |
|---|---|---|
| `--operator` | false | Confirm an operator action from a verified external caller |

## migrate status

Read the offline migration phase and rollback boundary

Agent safe: true. Operator only: false. Internal: false. Output schema: migrate-status.

| Argument | Required | Meaning |
|---|---|---|

## migrate abort

Restore verified legacy selection before native acceptance

Agent safe: false. Operator only: true. Internal: false. Output schema: migrate-abort.

| Argument | Required | Meaning |
|---|---|---|
| `--operator` | false | Confirm an operator action from a verified external caller |

## repair operation-totals

Rebuild operation totals by generation while the host service is stopped

Agent safe: false. Operator only: true. Internal: false. Output schema: repair-operation-totals.

| Argument | Required | Meaning |
|---|---|---|
| `--operator` | false | Confirm an operator action from a verified external caller |

## service run

Run the foreground host service in verified external operator context

Agent safe: false. Operator only: true. Internal: false. Output schema: service-run.

| Argument | Required | Meaning |
|---|---|---|

## service status

Read offline host service liveness

Agent safe: true. Operator only: false. Internal: false. Output schema: service-status.

| Argument | Required | Meaning |
|---|---|---|

## service ensure

Connect to or start the recorded owned host service

Agent safe: false. Operator only: true. Internal: false. Output schema: service-ensure.

| Argument | Required | Meaning |
|---|---|---|
| `--operator` | false | Confirm service recovery from a verified external caller |

## service stop

Stop the host service while preserving units

Agent safe: false. Operator only: true. Internal: false. Output schema: service-stop.

| Argument | Required | Meaning |
|---|---|---|
| `--operator` | false | Confirm an operator action from a verified external caller |

## operation show

Inspect a stored operation within the verified principal scope

Agent safe: true. Operator only: false. Internal: false. Output schema: operation-show.

| Argument | Required | Meaning |
|---|---|---|
| `operation_id` | true | Operation inspection ID |
| `--operator` | false | Inspect any host operation as a verified external operator |

## operation ls

List stored operations within the verified principal scope

Agent safe: true. Operator only: false. Internal: false. Output schema: operation-ls.

| Argument | Required | Meaning |
|---|---|---|
| `--state` | false | Operation state filter |
| `--unit` | false | Narrow the authorized set to a unit name |
| `--operator` | false | Inspect any host operation as a verified external operator |

## guide

Agent-facing guide to airship, rendered for the caller

Agent safe: true. Operator only: false. Internal: false. Output schema: commands.

| Argument | Required | Meaning |
|---|---|---|
| `--for` | false | audience (auto picks from whoami) |
| `--format` | false | output format |

## commands

The command catalog (machine-readable with --json)

Agent safe: true. Operator only: false. Internal: false. Output schema: commands.

| Argument | Required | Meaning |
|---|---|---|
| `--all` | false | include runner and internal commands |

## unit-commands

Commands and skills available to a unit on its host

Agent safe: true. Operator only: false. Internal: false. Output schema: unit-commands.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | unit target |
| `--refresh` | false | reload runtime command metadata instead of the 30-second cache |

## help

Help for one command

Agent safe: true. Operator only: false. Internal: false. Output schema: commands.

| Argument | Required | Meaning |
|---|---|---|
| `command` | false | command path, e.g. `move check` |

## schema

JSON Schemas for envelopes and outputs

Agent safe: true. Operator only: false. Internal: false. Output schema: commands.

| Argument | Required | Meaning |
|---|---|---|
| `name` | false | schema name (omit to list) |
| `--raw` | false | print the bare schema document with no envelope |

## whoami

Who is calling, and what that caller may do

Agent safe: true. Operator only: false. Internal: false. Output schema: whoami.

| Argument | Required | Meaning |
|---|---|---|

## version

Version, schema and API levels of this host

Agent safe: true. Operator only: false. Internal: false. Output schema: host.

| Argument | Required | Meaning |
|---|---|---|

## doctor

Check this host (and the mesh) for problems

Agent safe: true. Operator only: false. Internal: false. Output schema: check.

| Argument | Required | Meaning |
|---|---|---|
| `--mesh` | false | check every host reaches every other |
| `--canary` | false | start a throwaway stub unit end to end |
| `--live` | false | with --canary: use the real runtimes |
| `--repair` | false | rebuild missing state from tmux tags |
| `--strict` | false | treat warnings as failures |

## init

Set up airship on this host (home, frameworks, scheduler, tmux service)

Agent safe: false. Operator only: false. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `--framework` | false | default \| none \| PATH |
| `--permissions` | false | permission mode for this host |
| `--unattended` | false | Full Access (= --permissions unattended) |
| `--confirm` | false | typed confirmation phrase for a looser mode |
| `--no-scheduler` | false | skip the scheduler and tmux service (CI, containers); a later init keeps that choice |
| `--scheduler` | false | install the scheduler and tmux service even though an earlier init skipped them |
| `--host-mode` | false | worker maintenance: preserve pushed settings (used by host deploy and installer) |

## uninstall

Remove airship from this host (refused from inside a unit)

Agent safe: false. Operator only: true. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `--keep-data` | false | keep config, decisions, history, worktrees and audit |
| `--stop-units` | false | stop and archive live units first |

## tour

Throwaway walkthrough and live smoke test

Agent safe: true. Operator only: false. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `--runtime` | false | runtime for the tour units |
| `--keep` | false | keep the tour units afterwards |

## host setup-prompt

Render a self-contained agent brief for connecting a machine

Agent safe: true. Operator only: false. Internal: false. Output schema: host-setup.

| Argument | Required | Meaning |
|---|---|---|
| `target` | false | optional machine name or address hint |
| `--runtime` | false | setup assistant |

## host propose

Check a connection and request operator approval to add it

Agent safe: true. Operator only: false. Internal: false. Output schema: decision.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | new host id |
| `--ssh` | true | existing SSH config alias |
| `--note` | false | context for the user |
| `--as` | false | external asker label |

## host approve

Approve a machine proposal, deploy and return health to its agent

Agent safe: false. Operator only: true. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | machine proposal decision id |
| `--operator` | false | confirm an operator action from an external caller |

## host add

Add a host to the inventory and deploy to it

Agent safe: false. Operator only: true. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | host id |
| `--ssh` | true | ssh alias from ~/.ssh/config |
| `--label` | false | display name (≤32 chars; empty means none) |
| `--slots` | false | max live units of all roles, including in-place adoptees; reservations also occupy slots |
| `--min-free-pct` | false | skip placement below this free memory % |
| `--min-disk-gb` | false | skip placement below this free disk |
| `--tags` | false | comma-separated host tags |
| `--accepts` | false | roles this host runs |
| `--evacuate-target` | false | whether evacuate may move units here |
| `--extra-path` | false | dirs prepended to PATH on this host |
| `--permissions` | false | permission mode for the new host |
| `--confirm` | false | typed confirmation phrase for a looser mode |
| `--no-deploy` | false | only write the inventory entry |

## host ls

List hosts (config only, no ssh)

Agent safe: true. Operator only: false. Internal: false. Output schema: host.

| Argument | Required | Meaning |
|---|---|---|

## host show

One host: config, permissions, affected units, audit tail

Agent safe: true. Operator only: false. Internal: false. Output schema: host.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | host id |

## host check

Reachability, tmux, runtimes, scheduler, version skew

Agent safe: true. Operator only: false. Internal: false. Output schema: check.

| Argument | Required | Meaning |
|---|---|---|
| `id` | false | host id |
| `--all` | false | check every host |
| `--ssh` | false | check an alias before adding it (read-only) |

## host deploy

Install or update airship on a host

Agent safe: false. Operator only: true. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | host id, or `all` |

## host set

Change host options or its permission mode; a unit or another host files a proposal instead

Agent safe: false. Operator only: false. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | host id |
| `--label` | false | display name (≤32 chars; empty resets to the id) |
| `--slots` | false | max live units of all roles, including in-place adoptees; reservations also occupy slots |
| `--min-free-pct` | false | skip placement below this free memory % |
| `--min-disk-gb` | false | skip placement below this free disk |
| `--tags` | false | comma-separated host tags |
| `--accepts` | false | roles this host runs |
| `--evacuate-target` | false | whether evacuate may move units here |
| `--extra-path` | false | dirs prepended to PATH on this host |
| `--permissions` | false | new permission mode |
| `--unattended` | false | alias: on = Full Access (--permissions unattended), off = Asks first (--permissions ask) |
| `--confirm` | false | typed confirmation phrase when loosening |
| `--apply` | false | when running units pick up a mode change |

## host permissions

Permission mode of every host

Agent safe: true. Operator only: false. Internal: false. Output schema: host.

| Argument | Required | Meaning |
|---|---|---|

## host rm

Remove a host from the inventory

Agent safe: false. Operator only: false. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | host id |
| `--force` | false | forget it even with live units (never stops them) |
| `--uninstall` | false | run uninstall on that host first |

## config get

Read config (one key, or all)

Agent safe: true. Operator only: false. Internal: false. Output schema: config.

| Argument | Required | Meaning |
|---|---|---|
| `key` | false | dotted key |
| `--resolved` | false | apply defaults and the --host overlay |
| `--raw` | false | the file as is (works even when it doesn't validate) |

## config set

Set a config key and push host.json; a unit or another host files a proposal instead

Agent safe: false. Operator only: false. Internal: false. Output schema: config.

| Argument | Required | Meaning |
|---|---|---|
| `key` | true | dotted key |
| `value` | true | JSON when it parses, else a string |

## config unset

Remove a config key; a unit or another host files a proposal instead

Agent safe: false. Operator only: false. Internal: false. Output schema: config.

| Argument | Required | Meaning |
|---|---|---|
| `key` | true | dotted key |

## config push

Push host.json to hosts (applies hand edits)

Agent safe: false. Operator only: false. Internal: false. Output schema: config.

| Argument | Required | Meaning |
|---|---|---|

## config validate

Validate config.json

Agent safe: true. Operator only: false. Internal: false. Output schema: config.

| Argument | Required | Meaning |
|---|---|---|

## folders

List the folders inside one directory on a selected host

Agent safe: false. Operator only: true. Internal: false. Output schema: folders.

| Argument | Required | Meaning |
|---|---|---|
| `--path` | false | folder on the selected host; empty or ~ selects its home |
| `--prefix` | false | only folders whose name starts with this text, ignoring case |
| `--limit` | false | maximum folders, from 1 to 200 |

## projects

Project folders known on each host: repositories, session folders and recents

Agent safe: false. Operator only: true. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `--refresh` | false | rescan the host before answering |

## launch-options

Everything a new session can choose per host, served from the service cache

Agent safe: false. Operator only: false. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|

## repo ls

Repos and whether their .airship executables may run here

Agent safe: true. Operator only: false. Internal: false. Output schema: config.

| Argument | Required | Meaning |
|---|---|---|

## repo trust

Allow a repo's .airship executables to run on this host

Agent safe: false. Operator only: true. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `dir` | true | repo directory |
| `--operator` | false | confirm an operator action from an external caller |

## repo untrust

Stop trusting a repo's .airship executables

Agent safe: false. Operator only: false. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `dir` | true | repo directory |

## skill install

Install the generated airship skill

Agent safe: false. Operator only: false. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `--claude` | false | for Claude Code |
| `--codex` | false | for Codex |
| `--print` | false | print it instead |

## server status

The managed tmux server

Agent safe: true. Operator only: false. Internal: false. Output schema: host.

| Argument | Required | Meaning |
|---|---|---|

## server ensure

Start the managed tmux server if needed

Agent safe: true. Operator only: false. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|

## server rehost

Change what hosts the managed tmux server

Agent safe: false. Operator only: false. Internal: false. Output schema: host.

| Argument | Required | Meaning |
|---|---|---|
| `owner` | true | who hosts the server |
| `--app` | false | with `app`: the Airship.app bundle to use instead of the Applications folders |

## mobile serve

Serve the mobile companion through a trusted HTTPS proxy (foreground)

Agent safe: false. Operator only: true. Internal: false. Output schema: mobile.

| Argument | Required | Meaning |
|---|---|---|
| `--https-origin` | true | trusted HTTPS origin (no path) |
| `--port` | false | loopback HTTP port |
| `--enable` | false | allow implemented routes in one mobile feature group (repeatable, default none) |
| `--operator` | false | confirm an operator action from an external caller |

## runtimes ls

Installed runtimes, versions, logins and capabilities

Agent safe: true. Operator only: false. Internal: false. Output schema: models.

| Argument | Required | Meaning |
|---|---|---|

## runtimes sign-in-status

Check native sign-in and the current attempt on one host or all hosts

Agent safe: true. Operator only: false. Internal: false. Output schema: sign-in.

| Argument | Required | Meaning |
|---|---|---|
| `runtime` | true | runtime |
| `--account` | false | account name (defaults to the host default for this runtime) |

## runtimes sign-in

Start or repeat native sign-in on one host, or start missing sign-ins with --host all

Agent safe: false. Operator only: false. Internal: false. Output schema: sign-in.

| Argument | Required | Meaning |
|---|---|---|
| `runtime` | true | runtime |
| `--account` | false | account name (defaults to the host default for this runtime) |
| `--attempt` | false | single-host attempt returned by sign-in, required with --code or --cancel |
| `--code` | false | browser return code; sent only to the native login process |
| `--cancel` | false | cancel the specified attempt |

## runtimes update

Update runtime CLIs with their own updater and report old and new versions

Agent safe: false. Operator only: true. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `runtime` | false | only this runtime |

## accounts ls

Runtime accounts on one host or all hosts with identity, plan, usage windows and limits

Agent safe: true. Operator only: false. Internal: false. Output schema: accounts.

| Argument | Required | Meaning |
|---|---|---|
| `--refresh` | false | probe native sign-in state now |

## accounts add

Create a named account home on one host or ensure it exists on all hosts

Agent safe: false. Operator only: false. Internal: false. Output schema: accounts.

| Argument | Required | Meaning |
|---|---|---|
| `runtime` | true | runtime |
| `name` | true | account name (lowercase letters, digits, dashes) |

## accounts default

Use an account for new sessions of its runtime on a host

Agent safe: false. Operator only: false. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | account id (runtime:name) |

## accounts rm

Remove a named account and its home (refused while a live unit uses it)

Agent safe: false. Operator only: false. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | account id (runtime:name) |

## accounts sign-out

Sign an account out with its native runtime and verify the result

Agent safe: false. Operator only: true. Internal: false. Output schema: sign-out.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | account id (runtime:name) |
| `--force` | false | cancel pending sign-in and sign out even while live units use the account |

## accounts sign-in

Run the native login for an account in a managed pane and return its unit

Agent safe: false. Operator only: false. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | account id (runtime:name) |

## _runtime-helper

Run a bounded service-owned runtime helper

Agent safe: false. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `socket` | true | private helper socket |
| `nonce` | true | helper nonce |

## _sign-in

Drive one native sign-in attempt without recording native output

Agent safe: false. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `runtime` | true | runtime |
| `attempt` | true | attempt id |
| `--account` | false | account for this attempt |

## models ls

Model roster per runtime per host

Agent safe: true. Operator only: false. Internal: false. Output schema: models.

| Argument | Required | Meaning |
|---|---|---|
| `--runtime` | false | only this runtime |
| `--all` | false | include hidden entries |
| `--refresh` | false | bypass the 10-minute roster cache |

## models defaults

Effective model, effort and ctx limit per runtime × role

Agent safe: true. Operator only: false. Internal: false. Output schema: models-defaults.

| Argument | Required | Meaning |
|---|---|---|

## models use

Set the default model for a runtime (role, tier or host); a unit or another host files a proposal instead

Agent safe: false. Operator only: false. Internal: false. Output schema: models-defaults.

| Argument | Required | Meaning |
|---|---|---|
| `runtime` | true | runtime |
| `model` | true | model id, or `default` to inherit the next configured value |
| `--role` | false | which role default |
| `--tier` | false | write the tier's model instead |
| `--effort` | false | also set the effort |
| `--provider` | false | custom provider id |

## models ctx

Set the context limit for a runtime; a unit or another host files a proposal instead

Agent safe: false. Operator only: false. Internal: false. Output schema: models-defaults.

| Argument | Required | Meaning |
|---|---|---|
| `runtime` | true | runtime |
| `limit` | true | tokens (350k), a share (70%), or auto |

## providers add

Configure a Responses or Anthropic-compatible endpoint

Agent safe: false. Operator only: true. Internal: false. Output schema: providers.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true |  |
| `--name` | true |  |
| `--base-url` | true |  |
| `--wire-api` | false | chat requires a Responses-compatible gateway |
| `--header` | false | nonsecret header NAME=VALUE |
| `--model` | false | manual model id |
| `--stdin` | false | read API key from stdin |

## providers ls

Configured providers and host key availability

Agent safe: true. Operator only: false. Internal: false. Output schema: providers.

| Argument | Required | Meaning |
|---|---|---|

## providers rm

Remove a provider and its key on the selected host

Agent safe: false. Operator only: true. Internal: false. Output schema: providers.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true |  |

## providers key

Store or remove a host-local API key

Agent safe: false. Operator only: true. Internal: false. Output schema: providers.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true |  |
| `--stdin` | false | read key from stdin |
| `--remove` | false |  |

## providers test

Test the connection with one GET models request

Agent safe: false. Operator only: false. Internal: false. Output schema: providers.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true |  |

## _provider-in-use

Inspect saved provider references before metadata removal

Agent safe: false. Operator only: false. Internal: true. Output schema: providers.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true |  |

## providers models

List manual and fetched provider models

Agent safe: true. Operator only: false. Internal: false. Output schema: providers.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true |  |
| `--refresh` | false | fetch GET models now |

## _provider-exec

Execute the unit saved provider launch

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true |  |
| `--key` | false | saved runner step |
| `argv` | false |  |

## tiers ls

List effective tiers, ordered model options and role defaults

Agent safe: true. Operator only: false. Internal: false. Output schema: tiers.

| Argument | Required | Meaning |
|---|---|---|

## tiers set

Add or replace a tier. Omitted records from 'models use --tier' are deleted (units propose changes)

Agent safe: false. Operator only: false. Internal: false. Output schema: config.

| Argument | Required | Meaning |
|---|---|---|
| `name` | true | tier name |
| `definition` | true | object with use, effort by runtime and ordered options [{runtime, model, provider?, effort?}] |

## tiers rm

Remove a custom tier or restore a framework tier. This deletes its 'models use --tier' records (units propose changes)

Agent safe: false. Operator only: false. Internal: false. Output schema: config.

| Argument | Required | Meaning |
|---|---|---|
| `name` | true | tier name |

## tiers role

Set a role's default tier or omit the tier to reset it (units propose changes)

Agent safe: false. Operator only: false. Internal: false. Output schema: config.

| Argument | Required | Meaning |
|---|---|---|
| `role` | true | role name |
| `tier` | false | tier name |

## role ls

The framework's roles

Agent safe: true. Operator only: false. Internal: false. Output schema: roles.

| Argument | Required | Meaning |
|---|---|---|

## framework ls

Available frameworks

Agent safe: true. Operator only: false. Internal: false. Output schema: framework.

| Argument | Required | Meaning |
|---|---|---|

## framework show

A framework's README, blocks and provenance

Agent safe: true. Operator only: false. Internal: false. Output schema: framework.

| Argument | Required | Meaning |
|---|---|---|
| `name` | false | framework name or path |
| `--resolved` | false | the merged framework.json with $from provenance |
| `--render` | false | preview the launch brief for this role without running hooks |
| `--block` | false | only this block (roles.<name>, brief.<id>, tiers, …) |

## framework describe

Roles, tiers, settings and ticks (the app and guide feed)

Agent safe: true. Operator only: false. Internal: false. Output schema: framework-describe.

| Argument | Required | Meaning |
|---|---|---|

## framework use

Switch the active framework

Agent safe: false. Operator only: false. Internal: false. Output schema: framework.

| Argument | Required | Meaning |
|---|---|---|
| `name` | true | framework name or path |

## framework new

Scaffold a child framework

Agent safe: false. Operator only: false. Internal: false. Output schema: framework.

| Argument | Required | Meaning |
|---|---|---|
| `name` | true | new framework name |
| `--extends` | false | parent framework |
| `--block` | false | copy this block from the parent |

## framework eject

Flatten the framework chain into one standalone directory

Agent safe: false. Operator only: false. Internal: false. Output schema: framework.

| Argument | Required | Meaning |
|---|---|---|
| `name` | false | framework to eject (default: active) |
| `--to` | false | target directory |
| `--use` | false | switch to the ejected framework |

## framework diff

Changes against the parent or the ejected-from framework

Agent safe: true. Operator only: false. Internal: false. Output schema: framework.

| Argument | Required | Meaning |
|---|---|---|
| `name` | false | framework name |

## framework validate

Validate a framework

Agent safe: true. Operator only: false. Internal: false. Output schema: check.

| Argument | Required | Meaning |
|---|---|---|
| `name` | false | framework name or path |
| `--deep` | false | also run every hook in dry-run mode |
| `--strict` | false | unknown keys become errors |

## framework settings

Get or set framework settings

Agent safe: false. Operator only: false. Internal: false. Output schema: config.

| Argument | Required | Meaning |
|---|---|---|
| `key` | false | dotted setting key |
| `value` | false | new value (setting is a write) |

## usage

Local plan limits and retained session token spend

Agent safe: true. Operator only: false. Internal: false. Output schema: usage.

| Argument | Required | Meaning |
|---|---|---|

## status

Full view of every host

Agent safe: true. Operator only: false. Internal: false. Output schema: status.

| Argument | Required | Meaning |
|---|---|---|
| `--all` | false | include stopped units |
| `--brief` | false | only capacity and metrics (no screen captures) |
| `--no-history` | false | omit closed-unit history rows and report history_count (read rows with history ls) |
| `--watch` | false | stream status events until killed |
| `--interval` | false | seconds between --watch frames (min 2) |

## ls

Flat unit list across hosts

Agent safe: true. Operator only: false. Internal: false. Output schema: unit.

| Argument | Required | Meaning |
|---|---|---|
| `--all` | false | include stopped units |
| `--role` | false | only this role |
| `--parent` | false | only units launched by this unit |
| `--other` | false | include panes airship doesn't manage |
| `--dead` | false | only dead and stopped units |

## show

One unit in full, including observed exit status

Agent safe: true. Operator only: false. Internal: false. Output schema: unit.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | [host:]name |

## peek

The tail of a unit's screen

Agent safe: true. Operator only: false. Internal: false. Output schema: unit.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | [host:]name, or a pane ([host:]server:%pane) |
| `--lines` | false | lines to return (max 2000) |
| `--escapes` | false | keep SGR escape sequences |

## transcript

Structured conversation events for a unit

Agent safe: true. Operator only: false. Internal: false. Output schema: transcript.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | [host:]name |
| `--tail` | false | last N events |
| `--before` | false | page before this opaque cursor |
| `--after` | false | only events added or changed after this opaque cursor |
| `--follow` | false | print the page, then only new or changed events until stdin closes |
| `--session` | false | read a retained session id |
| `--around` | false | context centered on this event |
| `--full` | false | one event with untruncated text and diff |

## search

Search retained conversation history, newest first

Agent safe: true. Operator only: false. Internal: false. Output schema: search.

| Argument | Required | Meaning |
|---|---|---|
| `query` | true | literal case-insensitive substring |
| `target` | false | unit name or host:unit (omit for all units) |
| `--limit` | false | results per page (1–100) |
| `--before` | false | continue this query with an opaque cursor |

## wait

Block until a unit reaches a condition

Agent safe: true. Operator only: false. Internal: false. Output schema: unit.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | [host:]name |
| `--until` | true | condition |
| `--timeout` | false | seconds |

## history ls

Closed sessions, newest first

Agent safe: true. Operator only: false. Internal: false. Output schema: history.

| Argument | Required | Meaning |
|---|---|---|
| `--limit` | false | how many |
| `--name` | false | only this unit name |
| `--owner` | false | only units this unit ID launched, or operator |

## decisions ls

The decisions inbox

Agent safe: true. Operator only: false. Internal: false. Output schema: decision.

| Argument | Required | Meaning |
|---|---|---|
| `--status` | false | which decisions (open includes uncertain deliveries) |
| `--asker` | false | only this asker (unit or --as label) |

## decisions get

One decision (with --wait: poll until answered)

Agent safe: true. Operator only: false. Internal: false. Output schema: decision.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | decision id |
| `--wait` | false | poll every 2 s up to S seconds |

## decisions resolve

Close an uncertain answer after checking Terminal; sends no input

Agent safe: false. Operator only: true. Internal: false. Output schema: decision.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | decision id |
| `--operator` | false | confirm an operator action from an external caller |

## dialog

Read a unit's blocking dialog, or (operator) choose an option

Agent safe: false. Operator only: false. Internal: false. Output schema: blocked.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | [host:]name, or a pane ([host:]server:%pane) |
| `--choose` | false | choose highlighted option N once (operator only) |
| `--fingerprint` | false | the dialog fingerprint the choice was made for |
| `--review` | false | restrict to a managed unit ID and a single reviewed dialog |
| `--operator` | false | confirm an operator action from an external caller |

## start

Start a managed unit in its own tmux session (default host: local; use --host auto for placement)

Agent safe: true. Operator only: false. Internal: false. Output schema: unit.

| Argument | Required | Meaning |
|---|---|---|
| `name` | false | unit name (omitted: role template or role-N) |
| `--idle` | false | wait at the runtime prompt without a framework kickoff |
| `--role` | false | orchestrator \| lane \| agent \| a framework role |
| `--runtime` | false | agent runtime |
| `--cwd` | false | working directory on the target host |
| `--worktree` | false | new git worktree under $AIRSHIP_HOME/worktrees |
| `--allow-shared-worktree` | false | allow a directory inside a live unit-owned worktree |
| `--base` | false | worktree base ref (default: the remote's default branch) |
| `--branch` | false | worktree branch name |
| `--prompt` | false | first message |
| `--prompt-file` | false | first message from a file |
| `--tier` | false | model tier |
| `--provider` | false | custom provider id |
| `--model` | false | model id |
| `--effort` | false | effort level |
| `--ctx-limit` | false | refresh/compact point (350k, 70%) |
| `--permissions` | false | stricter than the host only |
| `--tag` | false | framework tag k=v |
| `--cap` | false | add capabilities to an agent (+inbox,+refresh,+restart) |
| `--set` | false | framework setting for this unit |
| `--resume` | false | start on an existing session id |
| `--account` | false | runtime account (default: the host default for the runtime) |
| `--request-id` | false | caller-chosen id; repeating it returns the unit the first request started (a retry reads --prompt-file again, so keep the file until the start is confirmed) |

## adopt

Bring a hand-started Claude or Codex pane under management

Agent safe: true. Operator only: false. Internal: false. Output schema: unit.

| Argument | Required | Meaning |
|---|---|---|
| `pane` | true | [host:]server:%pane |
| `--as` | false | unit name |
| `--runtime-home` | false | explicit runtime configuration home owned by the pane user |
| `--role` | false | role after adopting |
| `--in-place` | false | tag the pane where it is (default for agent) |
| `--reparent` | false | resume the same session on the airship server |
| `--wait` | false | reparent: wait up to S seconds for readiness (max 14400) |
| `--force` | false | reparent without waiting (loses the turn in flight) |

## release

Undo an in-place adopt (nothing is killed)

Agent safe: true. Operator only: false. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | [host:]name |

## send

Type a message into a unit through the ready gate

Agent safe: true. Operator only: false. Internal: false. Output schema: send.

| Argument | Required | Meaning |
|---|---|---|
| `--conversation-revision` | false | require this conversation revision before accepting input |
| `--launch-id` | false | require this launch before accepting input |
| `target` | true | [host:]name, or a pane ([host:]server:%pane) |
| `--text` | false | message text |
| `--file` | false | message from a file (- = stdin) |
| `--stdin` | false | message from stdin |
| `--attach` | false | local-host file reference (20 MiB each, 50 MiB total, 10 files) |
| `--attach-range` | false | local-host text file and inclusive line range PATH:START:END |
| `--attachment` | false | already staged host descriptor as JSON; validated on the unit host |
| `--queue` | false | if not ready, deliver at the next ready point |
| `--draft` | false | type without Return through the ready gate; cannot be queued |

## interrupt

Interrupt the current turn, keeping the session

Agent safe: true. Operator only: false. Internal: false. Output schema: interrupt.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | [host:]name |
| `--launch-id` | false | require this live launch |
| `--conversation-revision` | false | require this conversation revision |
| `--turn-id` | false | require this working turn |

## queue ls

List pending and recently delivered messages

Agent safe: true. Operator only: false. Internal: false. Output schema: queue.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | [host:]name |

## queue cancel

Cancel pending messages or dismiss uncertain delivery at a known revision

Agent safe: true. Operator only: false. Internal: false. Output schema: queue.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | [host:]name |
| `message_id` | true | queued message id |
| `--revision` | true | queue revision returned by queue ls |

## queue edit

Edit queued messages at a known revision

Agent safe: true. Operator only: false. Internal: false. Output schema: queue.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | [host:]name |
| `message_id` | true | queued message id |
| `--revision` | true | queue revision returned by queue ls |
| `--text` | true | replacement message text |

## queue reorder

Reorder queued messages at a known revision

Agent safe: true. Operator only: false. Internal: false. Output schema: queue.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | [host:]name |
| `message_ids` | true | all pending ids in the new order |
| `--revision` | true | queue revision returned by queue ls |

## upload

Copy local files to a host and print their paths there

Agent safe: true. Operator only: false. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `files` | true | local files or directories |

## attach

Attach a terminal to a unit or pane (the only interactive command)

Agent safe: false. Operator only: false. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | [host:]name, or a pane ([host:]server:%pane) |
| `--nest` | false | attach inside another tmux (TMUX unset) |
| `--shell` | false | open a plain login shell in the managed unit working directory |

## stop

Kill a unit's process tree (the unit stays; restart resumes it)

Agent safe: true. Operator only: false. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | [host:]name, or a pane ([host:]server:%pane) |
| `--launch-id` | false | require this launch |
| `--conversation-revision` | false | require this conversation revision |
| `--expected-session` | false | require this native session |
| `--expected-phase` | false | require this session phase |
| `--with-lanes` | false | also stop the unit's running lanes |

## restart

Respawn a unit on the same session id

Agent safe: true. Operator only: false. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | [host:]name, or a pane ([host:]server:%pane) |
| `--expected-session` | false | require this native session |
| `--expected-phase` | false | require this session phase |
| `--launch-id` | false | require this launch |
| `--conversation-revision` | false | require this conversation revision |
| `--message` | false | send this once ready |
| `--fresh` | false | start a new session instead |
| `--account` | false | continue the same conversation under another account |

## refresh

Request a context refresh now

Agent safe: true. Operator only: false. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | [host:]name, or a pane ([host:]server:%pane) |
| `--launch-id` | false | require this live launch |
| `--conversation-revision` | false | require this conversation revision |
| `--queue` | false | if the gate is closed, refresh at the next ready point |

## close

Archive a unit to history and remove it

Agent safe: true. Operator only: false. Internal: false. Output schema: history.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | [host:]name, or a pane ([host:]server:%pane) |
| `--launch-id` | false | require this launch |
| `--conversation-revision` | false | require this conversation revision |
| `--expected-session` | false | require this native session |
| `--expected-phase` | false | require this session phase |
| `--with-lanes` | false | also stop the unit's running lanes |

## title

Set a conversation display title, or restore automatic naming

Agent safe: true. Operator only: false. Internal: false. Output schema: unit.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | stable unit target |
| `text` | false | display title |
| `--launch-id` | false | expected launch identifier |
| `--conversation-revision` | false | expected conversation revision |
| `--expected-session` | false | expected native session; empty before binding |
| `--clear` | false | restore automatic naming |

## rename

Rename a unit

Agent safe: true. Operator only: false. Internal: false. Output schema: unit.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | [host:]name, or a pane ([host:]server:%pane) |
| `new` | true | new unit name |

## auto

Turn tick nudges and restarts on or off for a unit

Agent safe: true. Operator only: false. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | [host:]name, or a pane ([host:]server:%pane) |
| `--launch-id` | false | require this live launch |
| `--conversation-revision` | false | require this conversation revision |
| `state` | true | on or off |

## set

Change model, effort or ctx limit of a running unit

Agent safe: true. Operator only: false. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | [host:]name, or a pane ([host:]server:%pane) |
| `--provider` | false | custom provider id |
| `--model` | false | model id |
| `--effort` | false | effort level |
| `--launch-id` | false | require this live launch |
| `--conversation-revision` | false | require this conversation revision |
| `--ctx-limit` | false | refresh/compact point |
| `--apply` | false | when to restart for the change |

## history resume

Start a new unit on an archived session

Agent safe: true. Operator only: false. Internal: false. Output schema: unit.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | history id |
| `--as` | false | unit name (default: the original name) |

## history forget

Delete a history record

Agent safe: true. Operator only: false. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | history id |

## reap

Close finished oneshot units and dead agent panes into history

Agent safe: true. Operator only: false. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `--role` | false | only this role |

## lane

Start a framework role as a lane

Agent safe: true. Operator only: false. Internal: false. Output schema: unit.

| Argument | Required | Meaning |
|---|---|---|
| `role` | true | framework role |
| `ref` | false | the role's reference (issue, PR, text) |
| `flags` | false | After the role and optional ref, use --FLAG for true. Use --FLAG VALUE or --FLAG=VALUE for text, booleans and comma-separated lists. Run airship role ls --json on the target host to see declared flags. |
| `--tier` | false | model tier |
| `--runtime` | false | agent runtime |
| `--provider` | false | custom provider id |
| `--model` | false | model id |
| `--effort` | false | effort level |
| `--permissions` | false | stricter than the host only |
| `--set` | false | framework setting for this lane |
| `--prompt` | false | extra task text |
| `--name` | false | override the role's name template |
| `--cwd` | false | working directory on the selected host (~ for its home) |

## lane run

Run a plain command as a oneshot lane

Agent safe: true. Operator only: false. Internal: false. Output schema: unit.

| Argument | Required | Meaning |
|---|---|---|
| `name` | true | unit name |
| `--tag` | false | framework tag k=v |
| `--cwd` | false | working directory on the selected host (~ for its home) |
| `--worktree` | false | new git worktree |
| `--base` | false | worktree base ref |
| `argv` | false | command to run, after -- |

## lane ls

List lanes (= ls --role lane)

Agent safe: true. Operator only: false. Internal: false. Output schema: unit.

| Argument | Required | Meaning |
|---|---|---|
| `--all` | false | include stopped units |

## lane stop

Stop a lane (= stop)

Agent safe: true. Operator only: false. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | [host:]name |
| `--with-lanes` | false | also stop the unit's running lanes |

## lane reap

Reap one finished lane by name or all finished lanes

Agent safe: true. Operator only: false. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `name` | false | exact lane name |

## ask

File a decision for the operator

Agent safe: true. Operator only: false. Internal: false. Output schema: decision.

| Argument | Required | Meaning |
|---|---|---|
| `--question` | true | the question (≤200 chars) |
| `--rec` | true | your recommendation, correct if accepted verbatim (≤600) |
| `--option` | false | an answer option (≤6, each ≤200) |
| `--context` | false | context for the operator (≤400) |
| `--as` | false | asker label for outside callers |

## answer

Answer a decision (operator only; delivered verbatim)

Agent safe: false. Operator only: true. Internal: false. Output schema: decision.

| Argument | Required | Meaning |
|---|---|---|
| `id` | false | decision id |
| `--text` | false | the answer text |
| `--accept` | false | accept the recommendation verbatim; applies a settings proposal |
| `--choose` | false | choose option N verbatim |
| `--accept-all` | false | accept every open recommendation (or --ids / --asker) |
| `--ids` | false | with --accept-all: only these ids |
| `--asker` | false | with --accept-all: only this asker |
| `--operator` | false | confirm an operator action from an external caller |

## move

Move a running unit to another host

Agent safe: true. Operator only: false. Internal: false. Output schema: move-result.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | [host:]name, or a pane ([host:]server:%pane) |
| `--to` | true | destination host, or auto |
| `--workspace` | false | new or empty destination checkout folder; checked on destination |
| `--when` | false | idle: wait for the next idle point; now: interrupt |
| `--after-blockers` | false | wait for declared blockers instead of failing |
| `--leave` | false | turn these leavable fails into warns |
| `--carry` | false | session strategy |
| `--model` | false | model on the destination |
| `--effort` | false | effort on the destination |
| `--ctx-limit` | false | ctx limit on the destination |
| `--rename` | false | destination name when taken |
| `--note` | false | added to the resume prompt |
| `--strict` | false | every warn becomes a fail |
| `--detach` | false | return at once with {move_id, log} |

## move check

Read-only move preflight

Agent safe: true. Operator only: false. Internal: false. Output schema: move-report.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | [host:]name, or a pane ([host:]server:%pane) |
| `--to` | true | destination |
| `--workspace` | false | new or empty destination checkout folder; checked on destination |
| `--when` | false | idle or now |
| `--leave` | false | turn these leavable fails into warns |
| `--fresh` | false | ignore cached facts |

## move ls

Active, attention and recent moves

Agent safe: true. Operator only: false. Internal: false. Output schema: move-show.

| Argument | Required | Meaning |
|---|---|---|
| `--active` | false | only active moves |
| `--attention` | false | only moves that need attention |
| `--recent` | false | add the last 7 days |

## move show

One move: records, report, events, recovery commands, folders kept

Agent safe: true. Operator only: false. Internal: false. Output schema: move-show.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | move id |

## move wait

Follow a move until terminal; exits with its terminal code

Agent safe: true. Operator only: false. Internal: false. Output schema: move-result.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | move id |
| `--timeout` | false | seconds (timeout exits 13) |

## move resume

Continue or finish a move (idempotent)

Agent safe: true. Operator only: false. Internal: false. Output schema: move-result.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | move id |
| `--take-over` | false | override a stale driver lease |

## move cancel

Cancel a move before freeze

Agent safe: true. Operator only: false. Internal: false. Output schema: move-result.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | move id |

## move rollback

Roll a move back to its source

Agent safe: false. Operator only: false. Internal: false. Output schema: move-result.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | move id |
| `--dest-down` | false | the destination is known dead (operator only) |
| `--operator` | false | confirm an operator action from an external caller |

## evacuate

Move every movable unit off a host

Agent safe: false. Operator only: false. Internal: false. Output schema: move-result.

| Argument | Required | Meaning |
|---|---|---|
| `source` | true | host to empty |
| `--to` | false | destination hosts, or auto |
| `--when` | false | idle, or now (operator only) |
| `--only` | false | only these units |
| `--include-orchestrators` | false | also move orchestrators |
| `--after-blockers` | false | wait for declared blockers instead of failing |
| `--parallel` | false | moves in flight per destination |
| `--operator` | false | confirm an operator action from an external caller |

## exec

Run one headless agent turn (framework runners only)

Agent safe: false. Operator only: false. Internal: false. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `--key` | false | resumable step key |
| `--prompt-file` | false | prompt from a file |
| `--prompt` | false | prompt text |
| `--access` | false | read or write |
| `--runtime` | false | agent runtime |
| `--provider` | false | custom provider id |
| `--model` | false | model id |
| `--effort` | false | effort level |
| `--last-message` | false | write the final message here |
| `--again` | false | re-run a finished key |
| `--recover-only` | false | recover a structured turn from this launch without resubmitting |

## hook

Runtime hook or statusline entry (native stdin and stdout)

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `runtime` | true | runtime |
| `event` | true | native event name |
| `--statusline-command` | false | original statusline shell command (StatusLine only) |

## tick

One health tick

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `--fast` | false | the 60-second fast tick |

## _clear

Clear watcher for one unit

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `unit` | true | unit name |

## _finish

Record a oneshot unit's finish

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `unit` | true | unit name |

## _lane-done

Queue remote lane completions for their owner

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `target` | true | owner unit ID |

## _rehydrate

Rebuild dependencies in a workspace

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `dir` | true | workspace root |

## _host apply

Apply host.json pushed on stdin

Agent safe: false. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|

## _upload

Extract an upload tar stream from stdin into uploads/

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|

## _move check-source

Move host op: check-source

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | move id |
| `rest` | false | op arguments |

## _move check-dest

Move host op: check-dest

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | move id |
| `rest` | false | op arguments |

## _move reserve

Move host op: reserve

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | move id |
| `rest` | false | op arguments |

## _move export

Move host op: export

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | move id |
| `rest` | false | op arguments |

## _move send

Move host op: send

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | move id |
| `rest` | false | op arguments |

## _move recv

Move host op: recv

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | move id |
| `rest` | false | op arguments |

## _move prepare

Move host op: prepare

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | move id |
| `rest` | false | op arguments |

## _move fence

Move host op: fence

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | move id |
| `rest` | false | op arguments |

## _move commit

Move host op: commit

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | move id |
| `rest` | false | op arguments |

## _move release

Move host op: release

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | move id |
| `rest` | false | op arguments |

## _move finalize

Move host op: finalize

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | move id |
| `rest` | false | op arguments |

## _move abort

Move host op: abort

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | move id |
| `rest` | false | op arguments |

## _move rollback

Move host op: rollback

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | move id |
| `rest` | false | op arguments |

## _move cancel

Move host op: cancel

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | move id |
| `rest` | false | op arguments |

## _move show

Move host op: show

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | true | move id |
| `rest` | false | op arguments |

## _move units

Move host op: units

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | false | move id |
| `rest` | false | op arguments |

## _move gc

Move host op: gc

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `id` | false | move id |
| `rest` | false | op arguments |

## _stub-tui

The scripted fake TUI (stub runtime; --emulate for test fakes)

Agent safe: true. Operator only: false. Internal: true. Output schema: none.

| Argument | Required | Meaning |
|---|---|---|
| `--emulate` | false | imitate a real CLI |
