# airship CLI

Generated from `airship/cli/catalog.py`. Regenerate with:

```sh
python3.12 -c 'from airship.cli.catalog import _write_docs; _write_docs()'
```

Every command accepts `--json`. Commands never prompt; `attach` is interactive.

Fan-out retains useful data from answered failures. Doctor and framework validation merge all answered checks, prefix them with the host, and return the worst verdict (exit 6 or 14 for failed checks). Exit 8 means a host's command could not complete; only transport failures are unreachable. Status errors retain their actual cause, and an answered collection failure has `reachable:true` with a non-null `error`.

## Global flags

| Flag | Meaning |
|---|---|
| `--json` | JSON envelope on stdout |
| `--host` | where to run: a host id, auto (placement) or all (fan-out) |
| `--dry-run` | validate and plan; change nothing (write commands) |
| `-q, --quiet` | text mode: only the essential line |
| `-v, --verbose` | text mode: include passing checks, sources and timings |
| `-V, --version` | print the version and exit (alias of `airship version`) |

## Discover

### `guide`

Agent-facing guide to airship, rendered for the caller.

```text
airship guide [--for auto|external|orchestrator|lane] [--format md|skill|agents-md]
```

Effects: read. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema commands`; data reference `#/$defs/data_guide`.

| Argument | Meaning |
|---|---|
| `--for` | audience (auto picks from whoami) |
| `--format` | output format |
### `commands`

The command catalog (machine-readable with --json).

```text
airship commands [--all]
```

Effects: read. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema commands`; data reference `#/$defs/data_commands`.

| Argument | Meaning |
|---|---|
| `--all` | include runner and internal commands |
### `unit-commands`

Commands and skills available to a unit on its host.

```text
airship unit-commands <target> [--refresh]
```

Effects: read. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 3, 4, 7, 9.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema unit-commands`; data reference `#/$defs/data_unit-commands`.

| Argument | Meaning |
|---|---|
| `target` | unit target |
| `--refresh` | reload runtime command metadata instead of the 30-second cache |
### `help`

Help for one command.

```text
airship help [<command>]…
```

Effects: read. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema commands`; data reference `#/$defs/data_help`.

| Argument | Meaning |
|---|---|
| `command` | command path, e.g. `move check` |
### `schema`

JSON Schemas for envelopes and outputs.

```text
airship schema [<name>] [--raw]
```

Effects: read. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema commands`; data reference `#/$defs/data_schema`.

| Argument | Meaning |
|---|---|
| `name` | schema name (omit to list) |
| `--raw` | print the bare schema document with no envelope |
### `whoami`

Who is calling, and what that caller may do.

```text
airship whoami
```

Effects: read. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema whoami`; data reference `#/$defs/data_whoami`.
### `version`

Version, schema and API levels of this host.

```text
airship version
```

Effects: read. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 7.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema host`; data reference `#/$defs/data_version`.
### `doctor`

Check this host (and the mesh) for problems.

```text
airship doctor [--mesh] [--canary] [--live] [--repair] [--strict]
```

Effects: read. Agent safe: yes. Scope: fanout.

Exits: 0, 1, 2, 6, 7, 8.

`--host`: host id or all. `--dry-run`: unsupported.

JSON schema: `airship schema check`; data reference `#/$defs/data_doctor`.

| Argument | Meaning |
|---|---|
| `--mesh` | check every host reaches every other |
| `--canary` | start a throwaway stub unit end to end |
| `--live` | with --canary: use the real runtimes |
| `--repair` | rebuild missing state from tmux tags |
| `--strict` | treat warnings as failures |

## Setup

### `init`

Set up airship on this host (home, frameworks, scheduler, tmux service).

```text
airship init [--framework default|none|PATH] [--permissions ask|auto|unattended] [--unattended] [--confirm PHRASE] [--no-scheduler] [--scheduler] [--host-mode]
```

Effects: write. Agent safe: no. Scope: local.

Exits: 0, 1, 2, 6, 13, 14.

`--host`: host id. `--dry-run`: accepted.

Operator only: --permissions!=ask, --unattended.

| Argument | Meaning |
|---|---|
| `--framework` | default \| none \| PATH |
| `--permissions` | permission mode for this host |
| `--unattended` | Full Access (= --permissions unattended) |
| `--confirm` | typed confirmation phrase for a looser mode |
| `--no-scheduler` | skip the scheduler and tmux service (CI, containers); a later init keeps that choice |
| `--scheduler` | install the scheduler and tmux service even though an earlier init skipped them |
| `--host-mode` | worker maintenance: preserve pushed settings (used by host deploy and installer) |
### `uninstall`

Remove airship from this host (refused from inside a unit).

```text
airship uninstall [--keep-data] [--stop-units]
```

Effects: write. Agent safe: no. Scope: fanout.

Exits: 0, 1, 2, 6, 7, 8, 13.

`--host`: host id or all. `--dry-run`: accepted.

Operator only: always.

| Argument | Meaning |
|---|---|
| `--keep-data` | keep config, decisions, history, worktrees and audit |
| `--stop-units` | stop and archive live units first |
### `tour`

Throwaway walkthrough and live smoke test.

```text
airship tour [--runtime stub|claude|codex] [--keep]
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2, 3, 4, 5, 6, 7.

`--host`: host id. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `--runtime` | runtime for the tour units |
| `--keep` | keep the tour units afterwards |
### `host setup-prompt`

Render a self-contained agent brief for connecting a machine.

```text
airship host setup-prompt [<target>] [--runtime claude|codex]
```

Effects: read. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: unsupported. `--dry-run`: unsupported.

JSON schema: `airship schema host-setup`; data reference `#/$defs/data_host_setup-prompt`.

| Argument | Meaning |
|---|---|
| `target` | optional machine name or address hint |
| `--runtime` | setup assistant |
### `host propose`

Check a connection and request operator approval to add it.

```text
airship host propose <id> --ssh ALIAS [--note TEXT] [--as LABEL]
```

Effects: write. Agent safe: yes. Scope: controller.

Exits: 0, 1, 2, 6, 7.

`--host`: unsupported. `--dry-run`: accepted.

Related JSON schema: `airship schema decision`.

| Argument | Meaning |
|---|---|
| `id` | new host id |
| `--ssh` | existing SSH config alias |
| `--note` | context for the user |
| `--as` | external asker label |
### `host approve`

Approve a machine proposal, deploy and return health to its agent.

```text
airship host approve <id> [--operator]
```

Effects: write. Agent safe: no. Scope: controller.

Exits: 0, 1, 2, 4, 5, 6, 7, 8.

`--host`: unsupported. `--dry-run`: accepted.

Operator only: always.

| Argument | Meaning |
|---|---|
| `id` | machine proposal decision id |
| `--operator` | confirm an operator action from an external caller |
### `host add`

Add a host to the inventory and deploy to it.

```text
airship host add <id> --ssh ALIAS [--label L] [--slots N] [--heavy-slots N] [--min-free-pct N] [--min-disk-gb N] [--tags a,b] [--accepts orchestrator,lane,agent] [--evacuate-target on|off] [--extra-path DIR,…] [--permissions ask|auto|unattended] [--confirm PHRASE] [--no-deploy]
```

Effects: write. Agent safe: no. Scope: local.

Exits: 0, 1, 2, 6, 7, 13.

`--host`: host id. `--dry-run`: accepted.

Operator only: always.

| Argument | Meaning |
|---|---|
| `id` | host id |
| `--ssh` | ssh alias from ~/.ssh/config |
| `--label` | display name (≤32 chars) |
| `--slots` | max live units of all roles, including in-place adoptees; reservations also occupy slots |
| `--heavy-slots` | how many slots may be heavy |
| `--min-free-pct` | skip placement below this free memory % |
| `--min-disk-gb` | skip placement below this free disk |
| `--tags` | comma-separated host tags |
| `--accepts` | roles this host runs |
| `--evacuate-target` | whether evacuate may move units here |
| `--extra-path` | dirs prepended to PATH on this host |
| `--permissions` | permission mode for the new host |
| `--confirm` | typed confirmation phrase for a looser mode |
| `--no-deploy` | only write the inventory entry |
### `host ls`

List hosts (config only, no ssh).

```text
airship host ls
```

Effects: read. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema host`; data reference `#/$defs/data_host_ls`.
### `host show`

One host: config, permissions, affected units, audit tail.

```text
airship host show <id>
```

Effects: read. Agent safe: yes. Scope: local.

Exits: 0, 1, 2, 4.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema host`; data reference `#/$defs/data_host_show`.

| Argument | Meaning |
|---|---|
| `id` | host id |
### `host check`

Reachability, Python, tmux, runtimes, scheduler, version skew.

```text
airship host check [<id>] [--all] [--ssh ALIAS]
```

Effects: read. Agent safe: yes. Scope: local.

Exits: 0, 1, 2, 4, 6, 7.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema check`; data reference `#/$defs/data_host_check`.

| Argument | Meaning |
|---|---|
| `id` | host id |
| `--all` | check every host |
| `--ssh` | check an alias before adding it (read-only) |
### `host deploy`

Install or update airship on a host.

```text
airship host deploy <id>
```

Effects: write. Agent safe: no. Scope: local.

Exits: 0, 1, 2, 4, 7, 8, 13.

`--host`: host id. `--dry-run`: accepted.

Operator only: always.

| Argument | Meaning |
|---|---|
| `id` | host id, or `all` |
### `host set`

Change host options or its permission mode.

```text
airship host set <id> [--label L] [--slots N] [--heavy-slots N] [--min-free-pct N] [--min-disk-gb N] [--tags a,b] [--accepts orchestrator,lane,agent] [--evacuate-target on|off] [--extra-path DIR,…] [--permissions ask|auto|unattended | --unattended on|off] [--confirm PHRASE] [--apply next-restart|idle|now]
```

Effects: write. Agent safe: no. Scope: local.

Exits: 0, 1, 2, 4, 6, 8.

`--host`: host id. `--dry-run`: accepted.

Operator only: --permissions, --unattended.

| Argument | Meaning |
|---|---|
| `id` | host id |
| `--label` | display name (≤32 chars) |
| `--slots` | max live units of all roles, including in-place adoptees; reservations also occupy slots |
| `--heavy-slots` | how many slots may be heavy |
| `--min-free-pct` | skip placement below this free memory % |
| `--min-disk-gb` | skip placement below this free disk |
| `--tags` | comma-separated host tags |
| `--accepts` | roles this host runs |
| `--evacuate-target` | whether evacuate may move units here |
| `--extra-path` | dirs prepended to PATH on this host |
| `--permissions` | new permission mode |
| `--unattended` | alias: on = Full Access (--permissions unattended), off = Asks first (--permissions ask) |
| `--confirm` | typed confirmation phrase when loosening |
| `--apply` | when running units pick up a mode change |
### `host permissions`

Permission mode of every host.

```text
airship host permissions
```

Effects: read. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema host`; data reference `#/$defs/data_host_permissions`.
### `host rm`

Remove a host from the inventory.

```text
airship host rm <id> [--force] [--uninstall]
```

Effects: write. Agent safe: no. Scope: local.

Exits: 0, 1, 2, 4, 6, 7.

`--host`: host id. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `id` | host id |
| `--force` | forget it even with live units (never stops them) |
| `--uninstall` | run uninstall on that host first |
### `config get`

Read config (one key, or all).

```text
airship config get [<key>] [--resolved] [--raw]
```

Effects: read. Agent safe: yes. Scope: local.

Exits: 0, 1, 2, 4.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema config`; data reference `#/$defs/data_config_get`.

| Argument | Meaning |
|---|---|
| `key` | dotted key |
| `--resolved` | apply defaults and the --host overlay |
| `--raw` | the file as is (works even when it doesn't validate) |
### `config set`

Set a config key and push host.json.

```text
airship config set <key> <value>
```

Effects: write. Agent safe: no. Scope: local.

Exits: 0, 1, 2, 4, 6, 8.

`--host`: host id. `--dry-run`: accepted.

Related JSON schema: `airship schema config`.

| Argument | Meaning |
|---|---|
| `key` | dotted key |
| `value` | JSON when it parses, else a string |
### `config unset`

Remove a config key.

```text
airship config unset <key>
```

Effects: write. Agent safe: no. Scope: local.

Exits: 0, 1, 2, 4, 6, 8.

`--host`: host id. `--dry-run`: accepted.

Related JSON schema: `airship schema config`.

| Argument | Meaning |
|---|---|
| `key` | dotted key |
### `config push`

Push host.json to hosts (applies hand edits).

```text
airship config push
```

Effects: write. Agent safe: no. Scope: local.

Exits: 0, 1, 2, 4, 6, 8.

`--host`: host id or all. `--dry-run`: accepted.

Related JSON schema: `airship schema config`.
### `config validate`

Validate config.json.

```text
airship config validate
```

Effects: read. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema config`; data reference `#/$defs/data_config_validate`.
### `repo ls`

Repos and whether their .airship executables may run here.

```text
airship repo ls
```

Effects: read. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema config`; data reference `#/$defs/data_repo_ls`.
### `repo trust`

Allow a repo's .airship executables to run on this host.

```text
airship repo trust <dir> [--operator]
```

Effects: write. Agent safe: no. Scope: local.

Exits: 0, 1, 2, 4, 6.

`--host`: host id. `--dry-run`: accepted.

Operator only: always.

| Argument | Meaning |
|---|---|
| `dir` | repo directory |
| `--operator` | confirm an operator action from an external caller |
### `repo untrust`

Stop trusting a repo's .airship executables.

```text
airship repo untrust <dir>
```

Effects: write. Agent safe: no. Scope: local.

Exits: 0, 1, 2, 4.

`--host`: host id. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `dir` | repo directory |
### `skill install`

Install the generated airship skill.

```text
airship skill install (--claude | --codex | --print)
```

Effects: write. Agent safe: no. Scope: local.

Exits: 0, 1, 2.

`--host`: host id. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `--claude` | for Claude Code |
| `--codex` | for Codex |
| `--print` | print it instead |
### `server status`

The managed tmux server.

```text
airship server status
```

Effects: read. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema host`; data reference `#/$defs/data_server_status`.
### `server ensure`

Start the managed tmux server if needed.

```text
airship server ensure
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: host id. `--dry-run`: accepted.
### `server rehost`

Change what hosts the managed tmux server.

```text
airship server rehost <owner> [--app PATH]
```

Effects: write. Agent safe: no. Scope: local.

Exits: 0, 1, 2, 6.

`--host`: host id. `--dry-run`: accepted.

JSON schema: `airship schema host`; data reference `#/$defs/data_server_rehost`.

| Argument | Meaning |
|---|---|
| `owner` | who hosts the server |
| `--app` | with `app`: the Airship.app bundle to use instead of the Applications folders |
### `mobile serve`

Serve the mobile companion through a trusted HTTPS proxy (foreground).

```text
airship mobile serve --https-origin URL [--port N] [--operator]
```

Effects: write. Agent safe: no. Scope: local.

Exits: 0, 1, 2, 6, 7, 130.

`--host`: unsupported. `--dry-run`: accepted.

Operator only: always.

JSON schema: `airship schema mobile`; data reference `#/$defs/data_mobile_serve`.

| Argument | Meaning |
|---|---|
| `--https-origin` | trusted HTTPS origin (no path) |
| `--port` | loopback HTTP port |
| `--operator` | confirm an operator action from an external caller |

## Models and frameworks

### `runtimes ls`

Installed runtimes, versions, logins and capabilities.

```text
airship runtimes ls
```

Effects: read. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 7.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema models`; data reference `#/$defs/data_runtimes_ls`.
### `runtimes sign-in-status`

Check native sign-in and the current attempt on a host.

```text
airship runtimes sign-in-status <runtime>
```

Effects: read. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 7.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema sign-in`; data reference `#/$defs/data_runtimes_sign-in-status`.

| Argument | Meaning |
|---|---|
| `runtime` | runtime |
### `runtimes sign-in`

Start or repeat native account sign-in on a host, or update its active attempt.

```text
airship runtimes sign-in <runtime> [--attempt ID] [--code CODE | --cancel]
```

Effects: write. Agent safe: no. Scope: remote.

Exits: 0, 1, 2, 4, 5, 6, 7.

`--host`: host id. `--dry-run`: accepted.

JSON schema: `airship schema sign-in`; data reference `#/$defs/data_runtimes_sign-in`.

| Argument | Meaning |
|---|---|
| `runtime` | runtime |
| `--attempt` | attempt returned by sign-in; required with --code or --cancel |
| `--code` | browser return code; sent only to the native login process |
| `--cancel` | cancel the specified attempt |
### `_sign-in`

Drive one native sign-in attempt without recording native output.

```text
airship _sign-in <runtime> <attempt>
```

Effects: write. Agent safe: no. Scope: local.

Exits: 0, 1, 2.

`--host`: host id. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `runtime` | runtime |
| `attempt` | attempt id |
### `models ls`

Model roster per runtime per host.

```text
airship models ls [--runtime claude|codex] [--all] [--refresh]
```

Effects: read. Agent safe: yes. Scope: fanout.

Exits: 0, 1, 2, 7, 8.

`--host`: host id or all. `--dry-run`: unsupported.

JSON schema: `airship schema models`; data reference `#/$defs/data_models_ls`.

| Argument | Meaning |
|---|---|
| `--runtime` | only this runtime |
| `--all` | include hidden entries |
| `--refresh` | bypass the 10-minute roster cache |
### `models defaults`

Effective model, effort and ctx limit per runtime × role.

```text
airship models defaults
```

Effects: read. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 7.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema models-defaults`; data reference `#/$defs/data_models_defaults`.
### `models use`

Set the default model for a runtime (role, tier or host).

```text
airship models use <runtime> <model> [--role default|orchestrator|lane|agent] [--tier T] [--effort E] [--provider PROVIDER]
```

Effects: write. Agent safe: no. Scope: local.

Exits: 0, 1, 2, 4, 6, 8, 14.

`--host`: host id. `--dry-run`: accepted.

Related JSON schema: `airship schema models-defaults`.

| Argument | Meaning |
|---|---|
| `runtime` | runtime |
| `model` | model id, or `default` to inherit the next configured value |
| `--role` | which role default |
| `--tier` | write the tier's model instead |
| `--effort` | also set the effort |
| `--provider` | custom provider id |
### `models ctx`

Set the context limit for a runtime.

```text
airship models ctx <runtime> <N|PCT|auto>
```

Effects: write. Agent safe: no. Scope: local.

Exits: 0, 1, 2, 4, 6, 8.

`--host`: host id. `--dry-run`: accepted.

Related JSON schema: `airship schema models-defaults`.

| Argument | Meaning |
|---|---|
| `runtime` | runtime |
| `limit` | tokens (350k), a share (70%), or auto |
### `providers add`

Configure an OpenAI-compatible endpoint.

```text
airship providers add <id> --name NAME --base-url BASE_URL [--wire-api chat|responses] [--header HEADER]... [--model MODEL]... [--stdin]
```

Effects: write. Agent safe: no. Scope: controller.

Exits: 0, 1, 2, 4, 6, 7, 8.

`--host`: host id. `--dry-run`: accepted.

Operator only: always.

Related JSON schema: `airship schema providers`.

| Argument | Meaning |
|---|---|
| `id` |  |
| `--name` |  |
| `--base-url` |  |
| `--wire-api` |  |
| `--header` | nonsecret header NAME=VALUE |
| `--model` | manual model id |
| `--stdin` | read API key from stdin |
### `providers ls`

Configured providers and host key availability.

```text
airship providers ls
```

Effects: read. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 7.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema providers`; data reference `#/$defs/data_providers_ls`.
### `providers rm`

Remove a provider and its key on the selected host.

```text
airship providers rm <id>
```

Effects: write. Agent safe: no. Scope: controller.

Exits: 0, 1, 2, 4, 6, 7, 8.

`--host`: host id. `--dry-run`: accepted.

Operator only: always.

Related JSON schema: `airship schema providers`.

| Argument | Meaning |
|---|---|
| `id` |  |
### `providers key`

Store or remove a host-local API key.

```text
airship providers key <id> (--stdin | --remove)
```

Effects: write. Agent safe: no. Scope: remote.

Exits: 0, 1, 2, 6, 7.

`--host`: host id. `--dry-run`: accepted.

Operator only: always.

Related JSON schema: `airship schema providers`.

| Argument | Meaning |
|---|---|
| `id` |  |
| `--stdin` | read key from stdin |
| `--remove` |  |
### `providers test`

Test the connection with one GET models request.

```text
airship providers test <id>
```

Effects: read. Agent safe: no. Scope: remote.

Exits: 0, 1, 2, 4, 6, 7.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema providers`; data reference `#/$defs/data_providers_test`.

| Argument | Meaning |
|---|---|
| `id` |  |
### `providers models`

List manual and fetched provider models.

```text
airship providers models <id> [--refresh]
```

Effects: write. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 4, 6, 7.

`--host`: host id. `--dry-run`: accepted.

Related JSON schema: `airship schema providers`.

| Argument | Meaning |
|---|---|
| `id` |  |
| `--refresh` | fetch GET models now |
### `_provider-exec`

Execute the unit saved provider launch.

```text
airship _provider-exec <id> [--key KEY] -- ARGV…
```

Effects: interactive. Agent safe: yes. Scope: local.

Exits: 0, 1, 2, 6.

`--host`: unsupported. `--dry-run`: unsupported.

| Argument | Meaning |
|---|---|
| `id` |  |
| `--key` | saved runner step |
| `argv` |  |
### `tiers ls`

The framework's tiers with resolved models.

```text
airship tiers ls
```

Effects: read. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema tiers`; data reference `#/$defs/data_tiers_ls`.
### `role ls`

The framework's roles.

```text
airship role ls
```

Effects: read. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema roles`; data reference `#/$defs/data_role_ls`.
### `framework ls`

Available frameworks.

```text
airship framework ls
```

Effects: read. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema framework`; data reference `#/$defs/data_framework_ls`.
### `framework show`

A framework's README, blocks and provenance.

```text
airship framework show [<name>] [--resolved] [--render ROLE] [--block B]
```

Effects: read. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 4, 7, 14.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema framework`; data reference `#/$defs/data_framework_show`.

| Argument | Meaning |
|---|---|
| `name` | framework name or path |
| `--resolved` | the merged framework.json with $from provenance |
| `--render` | preview the launch brief for this role without running hooks |
| `--block` | only this block (roles.<name>, brief.<id>, tiers, …) |
### `framework describe`

Roles, tiers, settings and ticks (the app and guide feed).

```text
airship framework describe
```

Effects: read. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema framework-describe`; data reference `#/$defs/data_framework_describe`.
### `framework use`

Switch the active framework.

```text
airship framework use <NAME|PATH>
```

Effects: write. Agent safe: no. Scope: local.

Exits: 0, 1, 2, 4, 6, 8, 14.

`--host`: host id or all. `--dry-run`: accepted.

Related JSON schema: `airship schema framework`.

| Argument | Meaning |
|---|---|
| `name` | framework name or path |
### `framework new`

Scaffold a child framework.

```text
airship framework new <name> [--extends NAME] [--block B]...
```

Effects: write. Agent safe: no. Scope: local.

Exits: 0, 1, 2, 4, 6, 14.

`--host`: host id. `--dry-run`: accepted.

Related JSON schema: `airship schema framework`.

| Argument | Meaning |
|---|---|
| `name` | new framework name |
| `--extends` | parent framework |
| `--block` | copy this block from the parent |
### `framework eject`

Flatten the framework chain into one standalone directory.

```text
airship framework eject [<name>] [--to DIR] [--use]
```

Effects: write. Agent safe: no. Scope: local.

Exits: 0, 1, 2, 4, 6, 14.

`--host`: host id. `--dry-run`: accepted.

Related JSON schema: `airship schema framework`.

| Argument | Meaning |
|---|---|
| `name` | framework to eject (default: active) |
| `--to` | target directory |
| `--use` | switch to the ejected framework |
### `framework diff`

Changes against the parent or the ejected-from framework.

```text
airship framework diff [<name>]
```

Effects: read. Agent safe: yes. Scope: local.

Exits: 0, 1, 2, 4, 14.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema framework`; data reference `#/$defs/data_framework_diff`.

| Argument | Meaning |
|---|---|
| `name` | framework name |
### `framework validate`

Validate a framework.

```text
airship framework validate [<NAME|PATH>] [--deep] [--strict]
```

Effects: read. Agent safe: yes. Scope: fanout.

Exits: 0, 1, 2, 4, 7, 8, 14.

`--host`: host id or all. `--dry-run`: unsupported.

JSON schema: `airship schema check`; data reference `#/$defs/data_framework_validate`.

| Argument | Meaning |
|---|---|
| `name` | framework name or path |
| `--deep` | also run every hook in dry-run mode |
| `--strict` | unknown keys become errors |
### `framework settings`

Get or set framework settings.

```text
airship framework settings [<key>] [<value>]
```

Effects: read. Agent safe: no. Scope: local.

Exits: 0, 1, 2, 4, 6, 8, 14.

`--host`: host id. `--dry-run`: accepted.

JSON schema: `airship schema config`; data reference `#/$defs/data_framework_settings`.

| Argument | Meaning |
|---|---|
| `key` | dotted setting key |
| `value` | new value (setting is a write) |

## Read

### `usage`

Local plan limits and retained session token spend.

```text
airship usage
```

Effects: read. Agent safe: yes. Scope: fanout.

Exits: 0, 1, 2, 7, 8.

`--host`: host id or all. `--dry-run`: unsupported.

JSON schema: `airship schema usage`; data reference `#/$defs/data_usage`.
### `status`

Full view of every host.

```text
airship status [--brief] [--watch] [--interval S]
```

Effects: read. Agent safe: yes. Scope: fanout.

Exits: 0, 1, 2, 7, 8.

`--host`: host id or all. `--dry-run`: unsupported.

JSON schema: `airship schema status`; data reference `#/$defs/data_status`.

| Argument | Meaning |
|---|---|
| `--brief` | only capacity and metrics (no screen captures) |
| `--watch` | stream status events until killed |
| `--interval` | seconds between --watch frames (min 2) |
### `ls`

Flat unit list across hosts.

```text
airship ls [--role orchestrator|lane|agent] [--parent UNIT] [--other] [--dead]
```

Effects: read. Agent safe: yes. Scope: fanout.

Exits: 0, 1, 2, 7, 8.

`--host`: host id or all. `--dry-run`: unsupported.

JSON schema: `airship schema unit`; data reference `#/$defs/data_ls`.

| Argument | Meaning |
|---|---|
| `--role` | only this role |
| `--parent` | only units launched by this unit |
| `--other` | include panes airship doesn't manage |
| `--dead` | only dead and stopped units |
### `show`

One unit in full, including observed exit status.

```text
airship show <target>
```

Effects: read. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 4, 7, 9.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema unit`; data reference `#/$defs/data_show`.

| Argument | Meaning |
|---|---|
| `target` | [host:]name |
### `peek`

The tail of a unit's screen.

```text
airship peek <target> [--lines N] [--escapes]
```

Effects: read. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 4, 7, 9.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema unit`; data reference `#/$defs/data_peek`.

| Argument | Meaning |
|---|---|
| `target` | [host:]name, or a pane ([host:]server:%pane) |
| `--lines` | lines to return (max 2000) |
| `--escapes` | keep SGR escape sequences |
### `transcript`

Structured conversation events for a unit.

```text
airship transcript <target> [--tail N] [--before CURSOR] [--follow] [--session SESSION_ID] [--around EVENT_ID] [--full EVENT_ID]
```

Effects: read. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 4, 7, 9.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema transcript`; data reference `#/$defs/data_transcript`.

| Argument | Meaning |
|---|---|
| `target` | [host:]name |
| `--tail` | last N events |
| `--before` | page before this opaque cursor |
| `--follow` | follow file growth until stdin closes or the session changes |
| `--session` | read a retained session id |
| `--around` | context centered on this event |
| `--full` | one event with untruncated text and diff |
### `search`

Search retained conversation history, newest first.

```text
airship search <query> [<target>] [--limit N] [--before CURSOR]
```

Effects: read. Agent safe: yes. Scope: fanout.

Exits: 0, 1, 2, 4, 5, 7, 8.

`--host`: host id or all. `--dry-run`: unsupported.

JSON schema: `airship schema search`; data reference `#/$defs/data_search`.

| Argument | Meaning |
|---|---|
| `query` | literal case-insensitive substring |
| `target` | unit name or host:unit (omit for all units) |
| `--limit` | results per page (1–100) |
| `--before` | continue this query with an opaque cursor |
### `wait`

Block until a unit reaches a condition.

```text
airship wait <target> --until idle|ready|exited|needs_you|answered [--timeout S]
```

Effects: read. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 4, 5, 7, 9.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema unit`; data reference `#/$defs/data_wait`.

| Argument | Meaning |
|---|---|
| `target` | [host:]name |
| `--until` | condition |
| `--timeout` | seconds |
### `history ls`

Closed sessions, newest first.

```text
airship history ls [--limit N] [--name NAME]
```

Effects: read. Agent safe: yes. Scope: fanout.

Exits: 0, 1, 2, 7, 8.

`--host`: host id or all. `--dry-run`: unsupported.

JSON schema: `airship schema history`; data reference `#/$defs/data_history_ls`.

| Argument | Meaning |
|---|---|
| `--limit` | how many |
| `--name` | only this unit name |
### `decisions ls`

The decisions inbox.

```text
airship decisions ls [--status open|answered|delivery_unknown|resolved|all] [--asker A]
```

Effects: read. Agent safe: yes. Scope: fanout.

Exits: 0, 1, 2, 7, 8.

`--host`: host id or all. `--dry-run`: unsupported.

JSON schema: `airship schema decision`; data reference `#/$defs/data_decisions_ls`.

| Argument | Meaning |
|---|---|
| `--status` | which decisions (open includes uncertain deliveries) |
| `--asker` | only this asker (unit or --as label) |
### `decisions get`

One decision (with --wait: poll until answered).

```text
airship decisions get <id> [--wait S]
```

Effects: read. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 4, 5, 7, 9.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema decision`; data reference `#/$defs/data_decisions_get`.

| Argument | Meaning |
|---|---|
| `id` | decision id |
| `--wait` | poll every 2 s up to S seconds |
### `decisions resolve`

Close an uncertain answer after checking Terminal; sends no input.

```text
airship decisions resolve <id> [--operator]
```

Effects: write. Agent safe: no. Scope: remote.

Exits: 0, 1, 2, 4, 5, 6, 7, 9.

`--host`: host id. `--dry-run`: accepted.

Operator only: always.

Related JSON schema: `airship schema decision`.

| Argument | Meaning |
|---|---|
| `id` | decision id |
| `--operator` | confirm an operator action from an external caller |
### `dialog`

Read a unit's blocking dialog, or (operator) choose an option.

```text
airship dialog <target> [--choose N] [--fingerprint F] [--operator]
```

Effects: read. Agent safe: no. Scope: remote.

Exits: 0, 1, 2, 4, 5, 6, 7, 9.

`--host`: host id. `--dry-run`: accepted.

Operator only: --choose.

JSON schema: `airship schema blocked`; data reference `#/$defs/data_dialog`.

| Argument | Meaning |
|---|---|
| `target` | [host:]name, or a pane ([host:]server:%pane) |
| `--choose` | choose highlighted option N once (operator only) |
| `--fingerprint` | the dialog fingerprint the choice was made for |
| `--operator` | confirm an operator action from an external caller |

## Sessions

### `start`

Start a managed unit in its own tmux session (default host: local; use --host auto for placement).

```text
airship start [<name>] [--idle | --prompt T | --prompt-file F] [--role ROLE] [--runtime claude|codex] [--cwd DIR] [--worktree] [--allow-shared-worktree] [--base REF] [--branch B] [--tier T] [--provider ID] [--model M] [--effort E] [--ctx-limit N|PCT] [--weight light|heavy] [--permissions ask|auto] [--tag k=v]... [--cap +cap,…] [--set key=value]... [--resume SID]
```

Effects: write. Agent safe: yes. Scope: auto.

Exits: 0, 1, 2, 3, 4, 6, 7, 14.

`--host`: host id or auto. `--dry-run`: accepted.

Related JSON schema: `airship schema unit`.

| Argument | Meaning |
|---|---|
| `name` | unit name (omitted: role template or role-N) |
| `--idle` | wait at the runtime prompt without a framework kickoff |
| `--role` | orchestrator \| lane \| agent \| a framework role |
| `--runtime` | agent runtime |
| `--cwd` | working directory on the target host |
| `--worktree` | new git worktree under $AIRSHIP_HOME/worktrees |
| `--allow-shared-worktree` | allow a directory inside a live unit-owned worktree |
| `--base` | worktree base ref (default: the remote's default branch) |
| `--branch` | worktree branch name |
| `--prompt` | first message |
| `--prompt-file` | first message from a file |
| `--tier` | framework tier |
| `--provider` | custom provider id |
| `--model` | model id |
| `--effort` | effort level |
| `--ctx-limit` | refresh/compact point (350k, 70%) |
| `--weight` | placement weight |
| `--permissions` | stricter than the host only |
| `--tag` | framework tag k=v |
| `--cap` | add capabilities to an agent (+inbox,+refresh,+restart) |
| `--set` | framework setting for this unit |
| `--resume` | start on an existing session id |
### `adopt`

Bring a hand-started Claude or Codex pane under management.

```text
airship adopt <pane> [--as NAME] [--role agent|orchestrator] [--in-place | --reparent] [--wait S] [--force]
```

Effects: write. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 4, 5, 6, 7, 9.

`--host`: host id. `--dry-run`: accepted.

Related JSON schema: `airship schema unit`.

| Argument | Meaning |
|---|---|
| `pane` | [host:]server:%pane |
| `--as` | unit name |
| `--role` | role after adopting |
| `--in-place` | tag the pane where it is (default for agent) |
| `--reparent` | resume the same session on the airship server |
| `--wait` | reparent: wait up to S seconds for readiness (max 14400) |
| `--force` | reparent without waiting (loses the turn in flight) |
### `release`

Undo an in-place adopt (nothing is killed).

```text
airship release <target>
```

Effects: write. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 4, 6, 7, 9.

`--host`: host id. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `target` | [host:]name |
### `send`

Type a message into a unit through the ready gate.

```text
airship send <target> (--text T | --file F | --stdin) [--attach PATH]... [--attach-range REF]... [--attachment JSON]... [--queue] [--draft]
```

Effects: write. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 4, 5, 6, 7, 9.

`--host`: host id. `--dry-run`: accepted.

Related JSON schema: `airship schema send`.

| Argument | Meaning |
|---|---|
| `target` | [host:]name, or a pane ([host:]server:%pane) |
| `--text` | message text |
| `--file` | message from a file (- = stdin) |
| `--stdin` | message from stdin |
| `--attach` | local file to upload and reference (20 MiB each, 50 MiB total, 10 files) |
| `--attach-range` | local text file and inclusive line range PATH:START:END |
| `--attachment` | already staged host descriptor as JSON; validated on the unit host |
| `--queue` | if not ready, deliver at the next ready point |
| `--draft` | type without Return through the ready gate; cannot be queued |
### `interrupt`

Interrupt the current turn, keeping the session.

```text
airship interrupt <target>
```

Effects: write. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 4, 5, 6, 7, 9.

`--host`: host id. `--dry-run`: accepted.

JSON schema: `airship schema interrupt`; data reference `#/$defs/data_interrupt`.

| Argument | Meaning |
|---|---|
| `target` | [host:]name |
### `queue ls`

List pending and recently delivered messages.

```text
airship queue ls <target>
```

Effects: read. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 4, 6, 7, 9.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema queue`; data reference `#/$defs/data_queue_ls`.

| Argument | Meaning |
|---|---|
| `target` | [host:]name |
### `queue cancel`

Cancel queued messages at a known revision.

```text
airship queue cancel <target> <message_id> --revision REVISION
```

Effects: write. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 4, 5, 6, 7, 9.

`--host`: host id. `--dry-run`: accepted.

JSON schema: `airship schema queue`; data reference `#/$defs/data_queue_cancel`.

| Argument | Meaning |
|---|---|
| `target` | [host:]name |
| `message_id` | queued message id |
| `--revision` | queue revision returned by queue ls |
### `queue edit`

Edit queued messages at a known revision.

```text
airship queue edit <target> <message_id> --revision REVISION --text TEXT
```

Effects: write. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 4, 5, 6, 7, 9.

`--host`: host id. `--dry-run`: accepted.

JSON schema: `airship schema queue`; data reference `#/$defs/data_queue_edit`.

| Argument | Meaning |
|---|---|
| `target` | [host:]name |
| `message_id` | queued message id |
| `--revision` | queue revision returned by queue ls |
| `--text` | replacement message text |
### `queue reorder`

Reorder queued messages at a known revision.

```text
airship queue reorder <target> <message_ids>… --revision REVISION
```

Effects: write. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 4, 5, 6, 7, 9.

`--host`: host id. `--dry-run`: accepted.

JSON schema: `airship schema queue`; data reference `#/$defs/data_queue_reorder`.

| Argument | Meaning |
|---|---|
| `target` | [host:]name |
| `message_ids` | all pending ids in the new order |
| `--revision` | queue revision returned by queue ls |
### `upload`

Copy local files to a host and print their paths there.

```text
airship upload <file>…
```

Effects: write. Agent safe: yes. Scope: controller.

Exits: 0, 1, 2, 4, 6, 7, 9.

`--host`: host id. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `files` | local files or directories |
### `attach`

Attach a terminal to a unit or pane (the only interactive command).

```text
airship attach <target> [--nest] [--shell]
```

Effects: interactive. Agent safe: no. Scope: remote.

Exits: 0, 1, 2, 4, 6, 7, 9.

`--host`: host id. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `target` | [host:]name, or a pane ([host:]server:%pane) |
| `--nest` | attach inside another tmux (TMUX unset) |
| `--shell` | open a plain login shell in the managed unit working directory |
### `stop`

Kill a unit's process tree (the unit stays; restart resumes it).

```text
airship stop <target>
```

Effects: write. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 4, 5, 6, 7, 9.

`--host`: host id. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `target` | [host:]name, or a pane ([host:]server:%pane) |
### `restart`

Respawn a unit on the same session id.

```text
airship restart <target> [--message T] [--fresh]
```

Effects: write. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 4, 5, 6, 7, 9.

`--host`: host id. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `target` | [host:]name, or a pane ([host:]server:%pane) |
| `--message` | send this once ready |
| `--fresh` | start a new session instead |
### `refresh`

Request a context refresh now.

```text
airship refresh <target> [--queue]
```

Effects: write. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 4, 5, 6, 7, 9.

`--host`: host id. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `target` | [host:]name, or a pane ([host:]server:%pane) |
| `--queue` | if the gate is closed, refresh at the next ready point |
### `close`

Archive a unit to history and remove it.

```text
airship close <target>
```

Effects: write. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 4, 5, 6, 7, 9.

`--host`: host id. `--dry-run`: accepted.

Related JSON schema: `airship schema history`.

| Argument | Meaning |
|---|---|
| `target` | [host:]name, or a pane ([host:]server:%pane) |
### `rename`

Rename a unit.

```text
airship rename <target> <new>
```

Effects: write. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 4, 5, 6, 7, 9.

`--host`: host id. `--dry-run`: accepted.

Related JSON schema: `airship schema unit`.

| Argument | Meaning |
|---|---|
| `target` | [host:]name, or a pane ([host:]server:%pane) |
| `new` | new unit name |
### `auto`

Turn tick nudges and restarts on or off for a unit.

```text
airship auto <target> <state>
```

Effects: write. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 4, 6, 7, 9.

`--host`: host id. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `target` | [host:]name, or a pane ([host:]server:%pane) |
| `state` | on or off |
### `set`

Change model, effort or ctx limit of a running unit.

```text
airship set <target> [--provider ID] [--model M] [--effort E] [--ctx-limit N|PCT] [--apply next-restart|idle|now]
```

Effects: write. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 4, 5, 6, 7, 9.

`--host`: host id. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `target` | [host:]name, or a pane ([host:]server:%pane) |
| `--provider` | custom provider id |
| `--model` | model id |
| `--effort` | effort level |
| `--ctx-limit` | refresh/compact point |
| `--apply` | when to restart for the change |
### `history resume`

Start a new unit on an archived session.

```text
airship history resume <id> [--as NAME]
```

Effects: write. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 3, 4, 6, 7.

`--host`: host id. `--dry-run`: accepted.

Related JSON schema: `airship schema unit`.

| Argument | Meaning |
|---|---|
| `id` | history id |
| `--as` | unit name (default: the original name) |
### `history forget`

Delete a history record.

```text
airship history forget <id>
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2, 4.

`--host`: host id. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `id` | history id |
### `reap`

Close finished oneshot units and dead agent panes into history.

```text
airship reap [--role orchestrator|lane|agent]
```

Effects: write. Agent safe: yes. Scope: fanout.

Exits: 0, 1, 2, 7, 8.

`--host`: host id or all. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `--role` | only this role |

## Lanes

### `lane`

Start a framework role as a lane.

```text
airship lane <role> [<ref>] [--tier T] [--weight light|heavy] [--runtime claude|codex] [--provider ID] [--model M] [--effort E] [--permissions ask|auto] [--set k=v]... [--prompt T] [--name NAME]
```

Effects: write. Agent safe: yes. Scope: auto.

Exits: 0, 1, 2, 3, 4, 6, 7, 14.

`--host`: host id or auto. `--dry-run`: accepted.

Related JSON schema: `airship schema unit`.

| Argument | Meaning |
|---|---|
| `role` | framework role |
| `ref` | the role's reference (issue, PR, text) |
| `--tier` | framework tier |
| `--weight` | placement weight |
| `--runtime` | agent runtime |
| `--provider` | custom provider id |
| `--model` | model id |
| `--effort` | effort level |
| `--permissions` | stricter than the host only |
| `--set` | framework setting for this lane |
| `--prompt` | extra task text |
| `--name` | override the role's name template |
### `lane run`

Run a plain command as a oneshot lane.

```text
airship lane run <name> [--weight light|heavy] [--tag k=v]... [--cwd D | --worktree] [--base REF] -- ARGV…
```

Effects: write. Agent safe: yes. Scope: auto.

Exits: 0, 1, 2, 3, 4, 6, 7.

`--host`: host id or auto. `--dry-run`: accepted.

Related JSON schema: `airship schema unit`.

| Argument | Meaning |
|---|---|
| `name` | unit name |
| `--weight` | placement weight |
| `--tag` | framework tag k=v |
| `--cwd` | working directory |
| `--worktree` | new git worktree |
| `--base` | worktree base ref |
| `argv` | command to run, after -- |
### `lane ls`

List lanes (= ls --role lane).

```text
airship lane ls
```

Effects: read. Agent safe: yes. Scope: fanout.

Exits: 0, 1, 2, 7, 8.

`--host`: host id or all. `--dry-run`: unsupported.

JSON schema: `airship schema unit`; data reference `#/$defs/data_lane_ls`.
### `lane stop`

Stop a lane (= stop).

```text
airship lane stop <target>
```

Effects: write. Agent safe: yes. Scope: remote.

Exits: 0, 1, 2, 4, 5, 6, 7, 9.

`--host`: host id. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `target` | [host:]name |
### `lane reap`

Reap finished lanes (= reap --role lane).

```text
airship lane reap
```

Effects: write. Agent safe: yes. Scope: fanout.

Exits: 0, 1, 2, 7, 8.

`--host`: host id or all. `--dry-run`: accepted.

## Decide

### `ask`

File a decision for the operator.

```text
airship ask --question Q --rec R [--option O]... [--context C] [--as LABEL]
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2, 6.

`--host`: host id. `--dry-run`: accepted.

Related JSON schema: `airship schema decision`.

| Argument | Meaning |
|---|---|
| `--question` | the question (≤200 chars) |
| `--rec` | your recommendation, correct if accepted verbatim (≤600) |
| `--option` | an answer option (≤6, each ≤200) |
| `--context` | context for the operator (≤400) |
| `--as` | asker label for outside callers |
### `answer`

Answer a decision (operator only; delivered verbatim).

```text
airship answer [<id>] [--text T | --accept | --choose N | --accept-all] [--ids ID,…] [--asker A] [--operator]
```

Effects: write. Agent safe: no. Scope: remote.

Exits: 0, 1, 2, 4, 5, 6, 7, 8, 9.

`--host`: host id. `--dry-run`: accepted.

Operator only: always.

Related JSON schema: `airship schema decision`.

| Argument | Meaning |
|---|---|
| `id` | decision id |
| `--text` | the answer text |
| `--accept` | accept the recommendation verbatim |
| `--choose` | choose option N verbatim |
| `--accept-all` | accept every open recommendation (or --ids / --asker) |
| `--ids` | with --accept-all: only these ids |
| `--asker` | with --accept-all: only this asker |
| `--operator` | confirm an operator action from an external caller |

## Move

### `move`

Move a running unit to another host.

```text
airship move <target> --to HOST|auto [--when idle|now] [--after-blockers] [--leave ID[,ID]] [--carry auto|resume|handoff] [--model M] [--effort E] [--ctx-limit N] [--rename NEW] [--note TEXT] [--strict] [--detach]
```

Effects: write. Agent safe: yes. Scope: controller.

Exits: 0, 1, 2, 3, 4, 5, 6, 7, 9, 10, 11, 12, 13.

`--host`: unsupported. `--dry-run`: accepted.

Related JSON schema: `airship schema move-result`.

| Argument | Meaning |
|---|---|
| `target` | [host:]name, or a pane ([host:]server:%pane) |
| `--to` | destination host, or auto |
| `--when` | idle: wait for the next idle point; now: interrupt |
| `--after-blockers` | wait for declared blockers instead of failing |
| `--leave` | turn these leavable fails into warns |
| `--carry` | session strategy |
| `--model` | model on the destination |
| `--effort` | effort on the destination |
| `--ctx-limit` | ctx limit on the destination |
| `--rename` | destination name when taken |
| `--note` | added to the resume prompt |
| `--strict` | every warn becomes a fail |
| `--detach` | return at once with {move_id, log} |
### `move check`

Read-only move preflight.

```text
airship move check <target> --to HOST|auto|all [--when idle|now] [--leave ID,…] [--fresh]
```

Effects: read. Agent safe: yes. Scope: controller.

Exits: 0, 1, 2, 4, 6, 7, 9.

`--host`: unsupported. `--dry-run`: unsupported.

JSON schema: `airship schema move-report`; data reference `#/$defs/data_move_check`.

| Argument | Meaning |
|---|---|
| `target` | [host:]name, or a pane ([host:]server:%pane) |
| `--to` | destination |
| `--when` | idle or now |
| `--leave` | turn these leavable fails into warns |
| `--fresh` | ignore cached facts |
### `move ls`

Active, attention and recent moves.

```text
airship move ls [--active | --attention | --recent]
```

Effects: read. Agent safe: yes. Scope: fanout.

Exits: 0, 1, 2, 7, 8.

`--host`: host id or all. `--dry-run`: unsupported.

JSON schema: `airship schema move-show`; data reference `#/$defs/data_move_ls`.

| Argument | Meaning |
|---|---|
| `--active` | only active moves |
| `--attention` | only moves that need attention |
| `--recent` | add the last 7 days |
### `move show`

One move: records, report, events, recovery commands.

```text
airship move show <id>
```

Effects: read. Agent safe: yes. Scope: local.

Exits: 0, 1, 2, 4, 7.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema move-show`; data reference `#/$defs/data_move_show`.

| Argument | Meaning |
|---|---|
| `id` | move id |
### `move wait`

Follow a move until terminal; exits with its terminal code.

```text
airship move wait <id> [--timeout S]
```

Effects: read. Agent safe: yes. Scope: local.

Exits: 0, 1, 2, 3, 4, 5, 6, 7, 10, 11, 12, 13.

`--host`: host id. `--dry-run`: unsupported.

JSON schema: `airship schema move-result`; data reference `#/$defs/data_move_wait`.

| Argument | Meaning |
|---|---|
| `id` | move id |
| `--timeout` | seconds (timeout exits 13) |
### `move resume`

Continue or finish a move (idempotent).

```text
airship move resume <id> [--take-over]
```

Effects: write. Agent safe: yes. Scope: controller.

Exits: 0, 1, 2, 4, 7, 10, 11, 12, 13.

`--host`: unsupported. `--dry-run`: accepted.

Related JSON schema: `airship schema move-result`.

| Argument | Meaning |
|---|---|
| `id` | move id |
| `--take-over` | override a stale driver lease |
### `move cancel`

Cancel a move before freeze.

```text
airship move cancel <id>
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2, 4, 6.

`--host`: host id. `--dry-run`: accepted.

Related JSON schema: `airship schema move-result`.

| Argument | Meaning |
|---|---|
| `id` | move id |
### `move rollback`

Roll a move back to its source.

```text
airship move rollback <id> [--dest-down HOST] [--operator]
```

Effects: write. Agent safe: no. Scope: local.

Exits: 0, 1, 2, 4, 6, 7, 10, 11, 13.

`--host`: host id. `--dry-run`: accepted.

Operator only: --dest-down.

Related JSON schema: `airship schema move-result`.

| Argument | Meaning |
|---|---|
| `id` | move id |
| `--dest-down` | the destination is known dead (operator only) |
| `--operator` | confirm an operator action from an external caller |
### `evacuate`

Move every movable unit off a host.

```text
airship evacuate <host> [--to h1,h2|auto] [--when idle|now] [--only a,b] [--include-orchestrators] [--after-blockers] [--parallel N] [--operator]
```

Effects: write. Agent safe: no. Scope: controller.

Exits: 0, 1, 2, 3, 4, 6, 7, 8, 11, 12.

`--host`: unsupported. `--dry-run`: accepted.

Operator only: --when=now.

Related JSON schema: `airship schema move-result`.

| Argument | Meaning |
|---|---|
| `source` | host to empty |
| `--to` | destination hosts, or auto |
| `--when` | idle, or now (operator only) |
| `--only` | only these units |
| `--include-orchestrators` | also move orchestrators |
| `--after-blockers` | wait for declared blockers instead of failing |
| `--parallel` | moves in flight per destination |
| `--operator` | confirm an operator action from an external caller |

## Runner (inside lane panes)

### `exec`

Run one headless agent turn (framework runners only).

```text
airship exec [--key K] (--prompt-file F | --prompt T) [--access read|write] [--runtime R] [--provider ID] [--model M] [--effort E] [--last-message F] [--again]
```

Effects: write. Agent safe: no. Scope: local.

Exits: 0, 1, 2, 4, 5, 6, 7.

`--host`: unsupported. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `--key` | resumable step key |
| `--prompt-file` | prompt from a file |
| `--prompt` | prompt text |
| `--access` | read or write |
| `--runtime` | agent runtime |
| `--provider` | custom provider id |
| `--model` | model id |
| `--effort` | effort level |
| `--last-message` | write the final message here |
| `--again` | re-run a finished key |

## Internal

### `hook`

Runtime hook or statusline entry (native stdin and stdout).

```text
airship hook <runtime> <event> [--statusline-command COMMAND]
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: unsupported. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `runtime` | runtime |
| `event` | native event name |
| `--statusline-command` | original statusline shell command (StatusLine only) |
### `tick`

One health tick.

```text
airship tick [--fast]
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: unsupported. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `--fast` | the 60-second fast tick |
### `_clear`

Clear watcher for one unit.

```text
airship _clear <unit>
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: unsupported. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `unit` | unit name |
### `_finish`

Record a oneshot unit's finish.

```text
airship _finish <unit>
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: unsupported. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `unit` | unit name |
### `_rehydrate`

Rebuild dependencies in a workspace.

```text
airship _rehydrate <dir>
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: unsupported. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `dir` | workspace root |
### `_host apply`

Apply host.json pushed on stdin.

```text
airship _host apply
```

Effects: write. Agent safe: no. Scope: local.

Exits: 0, 1, 2, 6.

`--host`: unsupported. `--dry-run`: accepted.
### `_upload`

Extract an upload tar stream from stdin into uploads/.

```text
airship _upload
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2, 6.

`--host`: unsupported. `--dry-run`: accepted.
### `_move check-source`

Move host op: check-source.

```text
airship _move check-source <id> [<rest>]…
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: unsupported. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `id` | move id |
| `rest` | op arguments |
### `_move check-dest`

Move host op: check-dest.

```text
airship _move check-dest <id> [<rest>]…
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: unsupported. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `id` | move id |
| `rest` | op arguments |
### `_move reserve`

Move host op: reserve.

```text
airship _move reserve <id> [<rest>]…
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: unsupported. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `id` | move id |
| `rest` | op arguments |
### `_move export`

Move host op: export.

```text
airship _move export <id> [<rest>]…
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: unsupported. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `id` | move id |
| `rest` | op arguments |
### `_move send`

Move host op: send.

```text
airship _move send <id> [<rest>]…
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: unsupported. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `id` | move id |
| `rest` | op arguments |
### `_move recv`

Move host op: recv.

```text
airship _move recv <id> [<rest>]…
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: unsupported. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `id` | move id |
| `rest` | op arguments |
### `_move prepare`

Move host op: prepare.

```text
airship _move prepare <id> [<rest>]…
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: unsupported. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `id` | move id |
| `rest` | op arguments |
### `_move fence`

Move host op: fence.

```text
airship _move fence <id> [<rest>]…
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: unsupported. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `id` | move id |
| `rest` | op arguments |
### `_move commit`

Move host op: commit.

```text
airship _move commit <id> [<rest>]…
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: unsupported. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `id` | move id |
| `rest` | op arguments |
### `_move release`

Move host op: release.

```text
airship _move release <id> [<rest>]…
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: unsupported. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `id` | move id |
| `rest` | op arguments |
### `_move finalize`

Move host op: finalize.

```text
airship _move finalize <id> [<rest>]…
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: unsupported. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `id` | move id |
| `rest` | op arguments |
### `_move abort`

Move host op: abort.

```text
airship _move abort <id> [<rest>]…
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: unsupported. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `id` | move id |
| `rest` | op arguments |
### `_move rollback`

Move host op: rollback.

```text
airship _move rollback <id> [<rest>]…
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: unsupported. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `id` | move id |
| `rest` | op arguments |
### `_move cancel`

Move host op: cancel.

```text
airship _move cancel <id> [<rest>]…
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: unsupported. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `id` | move id |
| `rest` | op arguments |
### `_move show`

Move host op: show.

```text
airship _move show <id> [<rest>]…
```

Effects: read. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: unsupported. `--dry-run`: unsupported.

| Argument | Meaning |
|---|---|
| `id` | move id |
| `rest` | op arguments |
### `_move units`

Move host op: units.

```text
airship _move units [<id>] [<rest>]…
```

Effects: read. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: unsupported. `--dry-run`: unsupported.

| Argument | Meaning |
|---|---|
| `id` | move id |
| `rest` | op arguments |
### `_move gc`

Move host op: gc.

```text
airship _move gc [<id>] [<rest>]…
```

Effects: write. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: unsupported. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `id` | move id |
| `rest` | op arguments |
### `_stub-tui`

The scripted fake TUI (stub runtime; --emulate for test fakes).

```text
airship _stub-tui [--emulate claude|codex]
```

Effects: interactive. Agent safe: yes. Scope: local.

Exits: 0, 1, 2.

`--host`: unsupported. `--dry-run`: accepted.

| Argument | Meaning |
|---|---|
| `--emulate` | imitate a real CLI |
