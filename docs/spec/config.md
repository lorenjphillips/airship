# Config

This spec covers `config.json`: its schema and defaults, how settings are resolved, the host inventory and the `host.json` push, permission modes (Full Access is opt-in), model and context choice, and every file airship writes outside `AIRSHIP_HOME`, along with how `uninstall` reverses them.

Related specs: `00-architecture.md` (layout, controller and hosts), `cli.md` (the command catalog, envelope and exit codes), `runtimes.md` (exact argv per runtime), `frameworks.md` (`framework_overrides`, `framework_settings`, tiers), `moves.md` (`moves` keys used at run time), `tmux-and-decisions.md` (tmux server, `other` rows, decisions), `app.md` (Settings and Permissions sheets).

---

## 1. Files and roles

| File | Lives on | Written by | Read by |
|---|---|---|---|
| `$AIRSHIP_HOME/config.json` | the controller (one per install) | `init`, `config set\|unset`, `host add\|set\|rm`, `models use\|ctx`, or a text editor | the controller |
| `$AIRSHIP_HOME/host.json` | every host, including the controller | the controller's push (§5) | that host |
| SQLite host-push bookkeeping | controller service | push transactions | doctor/status: pushed_at, digest, stale |
| SQLite audit records | every host | service authorization transactions | host show, doctor |
| SQLite install records (`install.json` compatibility import/export) | every host | service tracked filesystem effects | uninstall, doctor (§8) |

- `AIRSHIP_HOME` defaults to `~/.airship`.
- The **controller** is the machine that holds `config.json`. It is usually the operator's laptop or desktop. A host that has only `host.json` is a **worker**. A single-machine install is a controller with an inventory of one, and it never uses ssh.
- **Effective config** on any machine: `config.json` if it exists, otherwise the `settings` block of `host.json`, otherwise built-in defaults. Commands that change config are refused on a worker with exit 6 `not_controller`, and the hint names the controller.
- Format: JSON, UTF-8, a single top-level object. Every key is optional. Unknown keys load with a warning in the envelope; `config set` on an unknown key exits 2. The JSON Schema ships as `airship schema config` (`airship/data/schemas/config.json`).
- Service writes use durable filesystem intents (temp/file fsync/rename/directory fsync) plus DB revision/digest reconciliation, per service.md §6. No database transaction spans file I/O. Hand edits are allowed. An invalid hand edit produces config_invalid diagnostics with path/line/key; service keeps the last valid applied config. Config-dependent mutations refuse rather than silently applying invalid policy. Raw/config validation and offline doctor remain available.

---

### External framework interpreter

Optional host-scoped `frameworks.python` is an absolute user interpreter path and is carried in
host.json resolved settings. For non-executable .py hooks and role.run runners, including
no-shebang files, it takes precedence over python3 from the respective hook or runner environment
PATH. An invalid explicit path does not silently switch
interpreters: record hook_interpreter_missing with a correction hint. Executable hooks/runners keep their
own language/shebang dispatch. This does not make any first-party path depend on Python;
frameworks.md §§6–7 own caller-specific hook/runner failure handling, callback authority and
runner Unit principal/step/session preservation across restart and move.

## 2. Example

A controller (`studio`) plus two workers. Running `init` writes only the keys that differ from the defaults. This example sets more of them to show the shape.

```json
{
  "version": 1,
  "self": "studio",
  "operator": "you",
  "framework": "default",
  "framework_settings": {"merge.mode": "ask"},
  "framework_overrides": {},

  "defaults": {"orchestrator_runtime": "claude", "lane_runtime": "codex", "agent_runtime": "claude"},

  "models": {
    "claude": {
      "default":      {"model": null, "effort": null},
      "orchestrator": {"model": "<model>", "effort": "high"},
      "lane":         {"model": null, "effort": null},
      "agent":        {"model": null, "effort": null},
      "windows":      {"<model>": 1000000},
      "extra":        []
    },
    "codex": {
      "default":      {"model": null, "effort": null},
      "lane":         {"model": "<model>", "effort": null}
    }
  },
  "context": {
    "claude": {"limit": null, "limit_pct": 70},
    "codex":  {"limit": null, "limit_pct": null}
  },
  "tiers": {"max": {"codex": {"model": "<model>"}}},

  "decisions": {"max_open": 5, "max_open_external": 20},
  "notify": {"desktop": "auto", "command": null},
  "tick": {"every_minutes": 10, "fast_seconds": 60, "restart_after_minutes": 30},
  "history": {"keep": 60},
  "tmux": {"socket": "airship", "watch": ["default"], "history_limit": 50000},
  "moves": {"idle_wait_s": 14400, "max_carry_mb": 500},

  "hosts": {
    "studio": {"label": "Studio", "ssh": "studio", "accepts": ["agent", "lane"], "evacuate_target": false,
               "slots": 3, "heavy_slots": 1},
    "box-a":  {"ssh": "box-a", "slots": 4, "heavy_slots": 2, "min_free_pct": 15, "tags": ["docker"],
               "permissions": {"mode": "unattended", "changed_at": 1792000000,
                               "changed_by": "operator (cli)", "previous": "ask"},
               "repos": {"git@github.com:you/app.git": "~/src/app"},
               "models": {"codex": {"lane": {"model": "<model>"}}}},
    "box-b":  {"ssh": "box-b", "slots": 2, "heavy_slots": 0, "accepts": ["lane"]}
  }
}
```

**With no config.json at all**, airship behaves as if it had `{"self": "local", "hosts": {"local": {}}}`: one host named `local`, the `default` framework, permission mode `ask`, and no model flags.

`init` or the first `host add` replaces this placeholder with a normalized short machine
hostname (or a generated `host-…` id for generic names), saved in `config.json`. Inventory
collisions receive a numeric suffix. The saved id survives later machine renames.
`local` cannot be added as a worker id. An existing controller named `local` migrates on
`init`, `host add` or `host deploy`: its inventory entry, host document, local unit and history
host fields, decision identity and pane tags are updated without restarting units. The next
`host deploy all` replaces the workers' controller and inventory copies. Their ids and
permission policies stay the same. Old worker documents remain readable until that push;
worker hints explain that legacy `local` means the machine holding `config.json`.
Native controller renaming preserves internal unit, launch, root and session identifiers.
The writer atomically updates host fields, scoped decision identities, saved launch metadata
and pending policy fences after publishing the renamed configuration. Pane host tags have
individual durable intents and are reconciled only against matching unit and launch receipts.
A foreground service reload is required after renaming; its managed units continue running.
An existing enrolled native transport identity first prepares a replacement private identity.
Through authenticated `_host apply`, every enrolled peer stages the replacement certificate in
its append-only trust inventory. A connection authenticated by that replacement must then
migrate the peer's controller and inventory IDs before revoking its previous controller pin.
Only after explicit acknowledgements from all recorded peers may the local writer activate the
replacement identity and migrate local IDs. Partial rotation keeps a persistent target and peer
receipts; retry resumes the same replacement identity. Scheduled work and unrelated mutations
remain fenced until the rename finishes. Unit processes and native sessions continue running. Interrupted configuration publication admits only its recorded old/new identity pair during
writer recovery. Existing event text and decision prose are never rewritten.
In-flight moves must finish before controller renaming (exit 13 `move_in_progress`);
the migration leaves their records intact.

A controller without an SSH alias is intentionally absent from a worker's `--host all`
targets, including status watches and doctor mesh checks. It remains in `host ls`, and
controller-only command hints name its label/id and SSH alias or explain that no inbound
route is configured. A controller with an alias and any unreachable worker still report
ordinary connection failures.

---

## 3. Schema and defaults

### 3.1 Top level

| Key | Type | Default | Meaning |
|---|---|---|---|
| `version` | int | `1` | Config schema major. A newer major than the CLI supports exits 2 `config_version`. |
| `self` | host id | `"local"` | The inventory entry for this machine (the controller). `init` sets it. |
| `operator` | string ≤40 | login name | The name shown in briefs (`{{operator}}`) and in `answered_by`. |
| `framework` | name or path | `"default"` | See `frameworks.md` §3.2. `"none"` drops the framework. |
| `framework_settings` | object, dotted keys | `{}` | Values for the framework's `settings` schema. |
| `framework_overrides` | object | `{}` | An inline framework layer (data only). See `frameworks.md` §5. |
| `defaults` | object | below | The runtime used for each role. |
| `models` | object | below | Model and effort per runtime and role (§7). |
| `context` | object | below | Context limit per runtime (§7). |
| `tiers` | object | `{}` | An overlay on the framework's tiers: `{<tier>: {<runtime>: {model?, effort?}}}`. It is applied after `framework_overrides`. |
| `decisions` | object | `{"max_open": 5, "max_open_external": 20, "keep_days": 90}` | `max_open`: the cap on open decisions per asker, including each `--as` label. `max_open_external`: the cap across all `--as` askers on one host. `keep_days`: answered and delivered decisions older than this are pruned. Field lengths are fixed (`cli.md` §4.2). |
| `notify` | object | `{"desktop": "auto", "command": null, "command_level": "normal"}` | `desktop`: `"auto"` (only when no app has read this host's status in the last 60 s), `true` or `false`. `command` is an argv list that gets each event as JSON on stdin, for events at or above `command_level`. See `tmux-and-decisions.md` §5.2. |
| `tick` | object | `{"every_minutes": 10, "fast_seconds": 60, "restart_after_minutes": 30, "max_restarts": 3}` | Scheduler intervals, the grace period before an exited unit is restarted, and the restart cap per 6 h. |
| `history` | object | `{"keep": 60}` | How many closed sessions to keep per host. |
| `tmux` | object | `{"socket": "airship", "watch": ["default"], "history_limit": 50000, "capture_budget": 40}` | See `tmux-and-decisions.md` §2. `watch: []` hides the user's own tmux servers. `capture_budget`: pane captures per status poll. |
| `moves` | object | see `moves.md` §21 | Move timeouts, caps and retention. |
| `hosts` | object | `{"local": {}}` | The inventory (§4). |

Allowed values for `defaults.*_runtime`: `claude` and `codex`. Built-in defaults: orchestrator `claude`, lane `codex`, agent `claude`. The `stub` runtime is accepted only when `AIRSHIP_TEST=1` is set or for `tour`.

### 3.2 Env vars

Env overrides config for a fixed list of variables. There is no generic mapping.

| Var | Overrides |
|---|---|
| `AIRSHIP_HOME` | the home dir |
| `AIRSHIP_JSON=1` | JSON output by default |
| `AIRSHIP_FRAMEWORK` | `framework` |
| `AIRSHIP_TMUX_SOCKET` | `tmux.socket` (test harnesses, or running next to another install) |
| `AIRSHIP_CTX_LIMIT` | the context limit for units started by this invocation (same formats as `--ctx-limit`) |
| `AIRSHIP_MOVE_<KEY>` | `moves.<key>` (lowercased) |
| `AIRSHIP_TEST=1` | enables `stub` and fault injection |

**Permission modes and models never come from env.**

---

## 4. Host inventory

`hosts` maps a host id (`^[a-z0-9][a-z0-9-]{0,31}$`; `all` and `auto` are reserved) to a host entry. Host ids appear in targets (`box-a:planner`), tmux tags, move ids and confirmation phrases.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `ssh` | string | none | The ssh alias from `~/.ssh/config`. It is ignored on the host whose id equals `self`. A host without `ssh` can be reached only locally. The alias must resolve on every machine that needs to reach the host; `doctor --mesh` checks this. |
| `label` | string ≤32 | the id | Display name (CLI, app, briefs). |
| `slots` | int ≥0 | `2` | The maximum number of live managed units of every role, including orchestrators and in-place adoptees. Active reservations also occupy slots. Watched panes that have not been adopted do not count. |
| `heavy_slots` | int ≥0 | `1` | How many of `slots` may be `heavy`. |
| `min_free_pct` | int 0–90 | `10` | Placement skips the host when free memory is below this. |
| `min_disk_gb` | number | `5` | Placement skips the host when free disk is below this. |
| `accepts` | list of roles | `["orchestrator", "lane", "agent"]` | Roles this host will run. |
| `tags` | list of strings | `[]` | Free-form tags. Roles may require them through `needs.host_tags`; for example, `docker` is preferred for units with owned containers. |
| `evacuate_target` | bool | `true` | Whether `evacuate` may move units here. |
| `permissions` | object | `{"mode": "ask"}` | See §6. Only `host set` writes it. |
| `repos` | object | `{}` | Remote URL to checkout path on this host (`~` allowed). This is optional: moves and roles find repos without it (`moves.md` §8.2). |
| `worktree_root` | path | `$AIRSHIP_HOME/worktrees` | Where airship creates worktrees. |
| `extra_path` | list of paths | `[]` | Prepended to PATH for every airship command on this host, including non-login ssh calls, and for pane commands. |
| `python` | nullable path | legacy-reference metadata | Preserved for import compatibility; null/ignored by native deployment, never an interpreter requirement. |
| `models`, `context`, `tiers`, `notify`, `moves`, `providers` | objects | none | **Host overlays.** They are deep-merged over the global key for units that run on this host. |

Native managed launches and runtime diagnostic probes read the current host `extra_path` in list
order before the service PATH. The managed tmux global PATH is refreshed on configuration
publication and before launch or probe. Changes apply without service reinstallation or restart;
already running unit processes retain their launch environment.
Configuration publication does not probe tmux when its selected socket is absent. An existing
socket still requires a successful server check and PATH refresh; failures remain visible.

Native placement reads authoritative live and pending reservations, including unexpired move
reservations, and the destination's current metrics. Unknown memory or disk readings refuse
placement. Free disk must be at least 5 decimal GB even when the configured minimum is lower.
Lanes never select an `operator`-tagged host. Role `needs.host_tags` requirements apply before
ranking. Eligible hosts rank by available slots, then free memory percentage, then ascending host
ID; explicit engine preferences precede that ranking. Automatic starts select at the origin and
repeat local capacity admission before the destination writer reserves a slot. Refusals return
`no_capacity` with every considered host's reasons. Status publishes the same capacity and metrics.

Commands (full flags in `cli.md`):

```
airship host add <id> --ssh <alias> [--label L] [--slots N] [--heavy-slots N] [--tags a,b] [--accepts r,…]
                 [--permissions ask|auto|unattended --confirm "<mode> <id>"]
airship host ls | show <id> | check <id> | deploy <id>|all | rm <id> [--force] [--uninstall]
airship host set <id> [--slots N] [--heavy-slots N] [--tags …] [--accepts …] [--label L] [--evacuate-target on|off]
airship host set <id> --permissions ask|auto|unattended [--confirm "<mode> <id>"] [--apply next-restart|idle|now]
airship host permissions [--json]
```

- `host add` writes the entry, runs `host deploy` (§5), and returns `host check`.
- `host rm` refuses with exit 6 `host_has_units` while the host has live units (`--force` only forgets the entry). `--uninstall` runs `uninstall` on the host first (§8.2).
- Editing `hosts.<id>.permissions` through `config set`/`unset` is always refused, for every caller, with exit 6 `protected_key` and the hint `airship host set <id> --permissions …`.
- Whether a repo's `.airship/` executables may run is decided per host by `airship repo trust` (`frameworks.md` §3.4), not by config.

---

## 5. host.json and the push

### 5.1 Contents

The controller generates one `host.json` per inventory host. It holds the effective config for that host, with overlays applied, plus enough of the inventory to place work and reach other hosts.

```json
{
  "schema": "airship/host/v1",
  "self": "box-a",
  "controller": "studio",
  "pushed_at": 1792000500,
  "airship_version": "1.0.0",
  "digest": "sha256:…",
  "host": {"label": "box-a", "slots": 4, "heavy_slots": 2, "min_free_pct": 15, "min_disk_gb": 5,
           "accepts": ["orchestrator", "lane", "agent"], "tags": ["docker"], "evacuate_target": true,
           "permissions": {"mode": "unattended", "changed_at": 1792000000, "changed_by": "operator (cli)", "previous": "ask"},
           "repos": {"git@github.com:you/app.git": "~/src/app"},
           "worktree_root": "~/.airship/worktrees", "extra_path": [], "python": null},
  "inventory": {
    "studio": {"ssh": "studio", "label": "Studio", "accepts": ["agent", "lane"], "tags": [], "slots": 3,
               "heavy_slots": 1, "evacuate_target": false, "permission_mode": "ask"},
    "box-b":  {"ssh": "box-b", "label": "box-b", "accepts": ["lane"], "tags": [], "slots": 2,
               "heavy_slots": 0, "evacuate_target": true, "permission_mode": "ask"}
  },
  "settings": {"operator": "you", "framework": "default", "framework_settings": {}, "framework_overrides": {},
               "defaults": {…}, "models": {…}, "context": {…}, "tiers": {…}, "decisions": {…},
               "notify": {…}, "tick": {…}, "history": {…}, "tmux": {…}, "moves": {…}}
}
```

- `digest` is the sha256 of the canonical JSON (sorted keys, no whitespace) of `host`, `inventory` and `settings`.
- Workers never edit `host.json`. A hand edit on a worker is overwritten by the next push, and `doctor` on that worker reports `digest mismatch`.
- The controller also writes its own `host.json`. That way every machine resolves policy the same way, and the code path that enforces permissions reads only `host.json` (§6.2).

### 5.2 When the controller pushes

| Trigger | Hosts pushed |
|---|---|
| `host add`, `host deploy <id>\|all` | that host (deploy also installs the native artifact, see `cli.md`) |
| `host set …` | that host, plus every other host (their `inventory` copy changes) |
| `config set\|unset` | every host whose effective `settings` changed; with `--host H`, that host only |
| `models use\|ctx` | same as `config set` |
| `config push [--host H\|all]` | as named. **This is how a hand edit to config.json takes effect.** |
| `framework use … [--host H\|all]` | as named (the framework chain syncs too; see `frameworks.md` §3.3) |

Mechanism: authenticated origin-service `_host apply` delegation, with the document on stdin. On the host:
1. Validate `schema`, `self` (it must equal the host's own id, or the host must be uninitialized) and `digest`.
2. Write the file atomically.
3. Apply side effects:
   - update service scheduling if tick intervals changed;
   - on a permission-mode change, commit the change to the local audit table and send the notification (§6.6).
4. Return `{applied: true, digest, previous_digest}`.

A local target is applied by its service through the same validated operation interface.

**Unreachable hosts.**
- The change still lands in `config.json`.
- the service host-push table marks that host `stale: true` with the pending digest. The command exits 8 `partial` and lists `stale: ["box-b"]`.
- The stale host keeps enforcing its last pushed `host.json`. That includes its last-known permission mode.
- `status` shows `config_stale: true` on the host. `doctor` and the next `config push` or `host deploy` retry the push. The tick on the controller also retries stale hosts.

**Version skew.** A host whose CLI is older than the document's `airship_version` major refuses the push with exit 6 `version_skew`. The remedy is `airship host deploy <id>`.

### 5.3 What workers use the inventory for

- `--host auto` placement and `--host all` fan-out run from any host. Orchestrators on workers launch lanes elsewhere.
- Move drivers and the tick reach peers through `inventory.<id>.ssh`.
- Placement on a worker only reads peers' capacity live. Their static fields come from the pushed inventory.

---

<a id="6-permission-modes-and-unattended"></a>

Native delegated publication carries additive `publication` metadata with the authenticated
controller generation, monotonically increasing configuration revision and permission apply
intent. The existing host document digest still covers host, inventory and settings. The
bounded delegated body is authenticated with the invocation. Workers verify the enrolled
controller, destination identity, generation, version, digest and revision before admitting a
recoverable host-file intent. Older conflicting revisions refuse. Matching digests acknowledge
without repeating policy or notification effects. Controllers clear stale state only for the
acknowledged current digest. Pending publication bytes and bounded retry backoff survive service
restart; retries process one eligible host at a time outside observation work.

## 6. Permission modes and Full Access

### 6.1 Modes

Permissions are set per host. **Agents ask before acting unless the operator has turned that off for the host.**

| Mode | Badge | What it means |
|---|---|---|
| `ask` (**default**) | "Asks first" | Agents edit files in their working directory and stop to ask before anything else. The question shows in Needs you, with a notification. |
| `auto` (opt-in, needs confirmation) | "Auto-review" | The runtime's own reviewer approves routine actions and still asks about risky ones. |
| `unattended` (opt-in, needs confirmation) | "Full Access" (amber) | Agents run any command without asking and with no sandbox. Use it only on a machine you would let a stranger type on. |

- `runtimes.md` owns the exact argv. In short:
  - `ask` passes Claude `--permission-mode acceptEdits` and Codex `-s workspace-write -a on-request`;
  - `auto` passes Claude `--permission-mode auto` and Codex `--approve-for-me`;
  - `unattended` passes `--dangerously-skip-permissions` or `--dangerously-bypass-approvals-and-sandbox`.
- Headless exec-mode lanes can't show a prompt. In `ask` they run sandboxed and non-interactive: denied commands fail and are reported in the lane's result.
- **airship always passes the mode explicitly.** A user's own default mode in `~/.claude/settings.json` or `~/.codex/config.toml` therefore can't silently loosen `ask`. The user's allow and deny rules still apply.
- **Degraded `auto`.** If the installed CLI lacks the `auto` flag, units run in `ask`, and status shows `permissions.degraded`. airship never falls back to a looser mode.
- **Unit overrides.** `start|lane --permissions <mode>` may only be **stricter** than the host's mode. A looser request exits 6 `permissions_exceed_host`. A unit's effective mode is the stricter of its own request and the host's mode, and it is recomputed at every start, restart, resume and move.
- **Role narrowing.** A role's `permissions.allow` applies only on `ask` and `auto` hosts. On `unattended` hosts core ignores it, including `access: read`; an explicit stricter unit mode still applies. Read access on restricted hosts resolves to `ask` with read-only narrowing. `show` and status report the saved launch mode and `permissions.read_only`, rather than recomputing from current host policy. Running units must be restarted (`airship restart <unit>`) to use changed launch permissions. An explicit headless `exec --access read` remains a restriction on every host.
- **Roles that need Full Access.** A framework role marked `requires_unattended: "required"` is refused on a host that isn't `unattended`, with exit 6 `needs_unattended`. The hint carries the exact `host set` command. A role marked `"recommended"` starts anyway, and its launch output includes the explanation block from §6.4.

### 6.2 Where the mode is enforced

- Each runtime adapter builds the permission flags **on the host that runs the unit**, from that host's `host.json` `host.permissions.mode`. The controller never sends permission flags.
- Moves follow the same rule: the destination host's mode always wins. Preflight warns when the mode changes (`moves.md` §11.6).
- Adopted-in-place panes keep whatever their own argv says. Status reports them as `source: "observed"` and flags `exceeds_host` when they are looser than the host.

### 6.3 Changing the mode (CLI)

```
airship host set <id> --permissions ask|auto|unattended [--confirm "<mode> <id>"] [--apply next-restart|idle|now]
airship host set <id> --unattended on|off            # alias for --permissions unattended|ask
airship init [--permissions MODE --confirm "<mode> <self>"]
airship host add <id> --ssh A [--permissions MODE --confirm "<mode> <id>"]
```

**Confirmation.**
- Switching **to** `unattended` or `auto` requires `--confirm "<mode> <host-id>"`, for example `--confirm "unattended box-a"`. Because the phrase names the host, a phrase copied for one host can't flip another.
- Switching to a stricter mode never needs confirmation.
- Without the right phrase, nothing changes. The command exits 2 `confirmation_required`, prints this block to stderr, and puts the same fields in `error.details`:

```
box-a would switch from "Asks first" to "Full Access".
  What it does:  new Claude/Codex sessions on box-a run every command without asking and without a sandbox.
  Running now:   3 units keep their current mode until they restart (--apply idle restarts them at their next idle point).
  How to undo:   airship host set box-a --permissions ask
To confirm, run:
  airship host set box-a --permissions unattended --confirm "unattended box-a"
```

```json
{"schema":"airship/v1","ok":false,"command":"host set","error":{"kind":"usage","code":"confirmation_required",
 "message":"switching box-a to Full Access needs confirmation","hint":"add --confirm \"unattended box-a\"",
 "details":{"from":"ask","to":"unattended","phrase":"unattended box-a",
            "affected_units":["builder-1","planner","review-7"],
            "explanation":"new Claude/Codex sessions on box-a run every command without asking and without a sandbox",
            "undo":"airship host set box-a --permissions ask"}}}
```

**Operator only.** These commands are `agent_safe: false`:
- `host set --permissions` / `--unattended`;
- `init --permissions`;
- `host add --permissions` with a non-default mode.

A caller inside a managed or adopted pane is refused with exit 6 `operator_only` before the phrase is checked (caller identity: `tmux-and-decisions.md`). The app always passes the phrase, after the user has typed the host id.

**What happens to running units.** This uses the shared `--apply` vocabulary:

| Apply | Effect |
|---|---|
| `next-restart` | Running units keep their mode until they next restart, resume or move. |
| `idle` | Each affected unit restarts at its next ready point (idle, no dialog, no draft), on the same session id, with the new flags. The service schedules this apply. Until then the unit shows `permissions.pending`. |
| `now` | Interrupt, then restart on the same session. The in-flight turn re-runs. |

- Explicit **stricter** permission changes default to `idle`. `next-restart` may be chosen to preserve running work.
- **Looser** changes default to `next-restart`, so nothing is disrupted.
- Adopted-in-place units are never restarted. They are listed under `skipped`.
- Deploy and ordinary config pushes always defer policy changes to `next-restart`, including stricter policies.
  Tick reconciliation uses the same rule; only an explicit `--apply idle|now` request authorizes a policy restart.
  Running units retain their current mode and expose the pending policy until restarted, resumed or moved.
- Pending idle applies recheck the unit identity and ready gate under its lock. Session units must have a saved
  runtime launch spec, session id and available transcript. If a conversation cannot be resumed safely, tick
  reports `restart needed` and leaves the running unit and pending change intact. It never starts a fresh
  conversation as a fallback for an idle apply, including on a reparented unit.

A successful change does four things:
1. writes `hosts.<id>.permissions = {mode, changed_at, changed_by, previous}`;
2. pushes `host.json` (§5.2);
3. commits an audit record;
4. returns `{host, from, to, apply, will_restart: [...], unchanged: [...], skipped: [...], undo, policy_stale}` (`cli.md` §6.2). `--dry-run` returns the same plan plus `affected_units` without the phrase and without changing anything.

If the host is unreachable: exit 8, `policy_stale: true`, and the host keeps its old mode until the next push succeeds.

### 6.4 Seeing the mode (always visible)

| Surface | What it shows |
|---|---|
| `status` (text) | A first line per non-`ask` host: `! box-a: FULL ACCESS — agents run commands without asking (airship host set box-a --permissions ask)`. |
| `status --json` | Host `permissions{mode, label, changed_at, changed_by, previous, policy_stale, supported, degraded}`. Unit `permissions{mode, source: host\|unit\|observed, matches_host, exceeds_host, pending}`. |
| `host permissions` | One table: host, mode, since, changed by, units running looser than the mode, stale. |
| `host show <id>` | The mode, the explanation line, the undo command, and the last 5 audit entries. |
| `start`, `lane`, `adopt`, `move` | Every launch line ends with `· asks first`, `· auto-review` or `· FULL ACCESS`. JSON adds `data.permissions{mode, label, explanation, undo}`. |
| `start --role orchestrator` on a host that isn't `unattended`, and `lane` of a role marked `recommended` | The block below (this is the one canonical copy; `frameworks.md` §13.9 refers to it). |
| `whoami`, `doctor` | The mode of the current host. `doctor` lists every host's mode and any `degraded` or `policy_stale` state. |
| App | A badge in every host header (text plus icon, never an icon alone): "Asks first", "Auto-review" or amber "Full Access". A footer shows "N hosts with Full Access" when N > 0. Unit rows show a chip only when the unit differs from its host. See `app.md`. |

The block printed by `start --role orchestrator` on an `ask` host (on an `auto` host the first line reads `AUTO-REVIEW` and the body says the runtime's reviewer decides routine actions):

```
Permission mode on box-a: ASKS FIRST
  The orchestrator stops for you on any command outside its allowlist (the role's `permissions.allow`). You get a notification
  and it shows "needs you" until you answer (airship dialog planner, or airship attach planner).
  Lanes are unaffected: they run restricted and never stop to ask (denied commands are listed in their result).
  To use Full Access on box-a: airship host set box-a --permissions unattended --confirm "unattended box-a"
  To undo later:              airship host set box-a --permissions ask
```

### 6.5 App flow (summary; `app.md` owns the details)

1. Clicking a host badge opens the Permissions sheet. It has three radio cards, each with its one-line explanation, a "Details" disclosure listing the exact flags per runtime, and "What can go wrong".
2. The sheet lists "Affects running units", with the apply choice preselected: next idle point when going stricter, next restart when going looser.
3. For Full Access or Auto-review, the confirm button stays disabled until the user types the host id. The button reads "Turn on Full Access for box-a", and the app sends the same `--confirm` phrase the CLI requires.
4. After a change, a toast "box-a is now Full Access · Undo" stays up for 30 s. The sheet keeps "Changed 3 min ago from Asks first by you · Undo" for 24 h. Undoing back to a looser mode asks for the typed host id again.

### 6.6 Audit, notifications, hand edits

Native permission publication commits audit, notification intent and pending unit permission
replacement with its configuration receipt. Host changes use the existing pending-policy and
same-session restart machinery, preserving stricter unit overrides. A live context-only apply
shortcut must also compare both saved and launch permission modes. Native desktop delivery
claims one durable notification attempt before invoking the platform notifier. An interrupted
or failed attempt remains unknown and never automatically repeats. Test service guards leave
notifications pending without invoking a desktop notifier.

- SQLite audit records: `{ts, command, args, caller: {kind: unit|external, unit?, client, tty?, ssh_client?}, host, from, to, result}` (the `cli.md` §4.2 shape; `from`/`to` only for permission changes). They are committed on the controller and, through authenticated _host apply delegation, on the target host. `changed_by` in the permission record is a display string: `operator (cli)`, `operator (app)` or `file-edit`.
- Every mode change notifies on the app and on the desktop notifier: "box-a permission mode changed to Full Access (by operator via cli)".
- **Hand edits.** `config push` and `host deploy` compare each host's mode with the last pushed mode in the service host-push table.
  - A change without a matching audit record is pushed with `changed_by: "file-edit"`, recorded in the audit log, and announced: "box-a permission mode changed to Full Access by a config file edit".
  - A hand edit does nothing until it is pushed. Until then `status` shows `config_stale: true` for that host.
- `docs/security.md` states the boundary plainly. The operator-only guard stops well-meaning agents; it is not a sandbox. An `unattended` agent runs as you, and `ask` is the real boundary.

---

## 7. Models and context

Users choose default models, effort and context limits for each runtime and role, globally or per host. **Nothing shipped names a model.** With an empty config, airship passes no model flag (`--model`/`-m`), and each CLI uses its own default or the user's own CLI setting. It passes no effort flag either, unless a tier sets one. `init` never prompts. It prints: `no default models set: claude and codex will use their own defaults (airship models use …)`.

### 7.1 Keys

```json
"models": {
  "<runtime>": {
    "default":      {"model": null, "effort": null},
    "orchestrator": {"model": null, "effort": null},
    "lane":         {"model": null, "effort": null},
    "agent":        {"model": null, "effort": null},
    "windows":      {},
    "extra":        []
  }
},
"context": {
  "claude": {"limit": null, "limit_pct": 70},
  "codex":  {"limit": null, "limit_pct": null}
},
"tiers": {"<tier>": {"<runtime>": {"model": null, "effort": null}}}
```

| Key | Meaning |
|---|---|
| `models.<rt>.<role>.model` | A model id or alias passed to the runtime. `null` means fall through to the next level of §7.2. |
| `models.<rt>.<role>.effort` | Claude: `low medium high xhigh max`. Codex: the model's `supported_reasoning_levels`. |
| `models.<rt>.windows` | `{<model id>: tokens}`. Tells airship a context window it can't discover. Mostly useful for Claude. |
| `models.<rt>.extra` | Model ids to add to the picker roster. |
| `context.<rt>.limit` | The absolute token limit at which refresh (Claude) or compaction (Codex) happens. Accepts an int or `"350k"`. |
| `context.<rt>.limit_pct` | 1–95. The limit is derived as `floor(window × pct / 100)`. |
| `tiers.<tier>.<rt>` | Model and/or effort for a framework tier. The default framework's tiers set effort only. |

`<rt>` is `claude` or `codex`. `<role>` is `orchestrator`, `lane` or `agent`. All of these keys may also appear under `hosts.<id>` as overlays.

### 7.2 Resolution

Resolution happens per unit and per field, on the host that runs the unit. The first non-null value wins.

```
model     --model
          > tier(--tier, else the role's default tier) → tiers.<t>.<rt>.model (host overlay, then global)
          > hosts.<h>.models.<rt>.<role>.model > models.<rt>.<role>.model
          > hosts.<h>.models.<rt>.default.model > models.<rt>.default.model
          > none (no flag; the runtime decides)

effort    --effort > tier effort (config tiers, then the framework tier) > the same chain with .effort > none

ctx_limit --ctx-limit > AIRSHIP_CTX_LIMIT > unit state (restart/resume)
          > hosts.<h>.context.<rt>.limit > context.<rt>.limit
          > floor(window(model) × limit_pct/100), limit_pct from the host overlay, then global, then built-in
            (built-in: claude 70, codex null)
          > runtime-native: Codex compacts at its own point, and no window flags are passed
```

- **Unit state sticks.** On restart and resume, the unit keeps its recorded `model`, `effort` and context policy. Absolute limits retain their token value; derived limits retain their percentage of the current best window. Changing a default never touches a recorded policy. Only `airship set <unit>` (§7.4) does.
- **On a move**, the unit's `model_source` decides (`moves.md` §11.7):
  - `explicit` is kept; if the destination's roster lacks it, the move warns and launches it unchanged;
  - `tier:<t>` and `default` are re-resolved there.
- `window(none)` is the window of the runtime's default model, from the roster (§7.3).
- **Codex sizing.** With a limit set, airship passes `model_context_window` and `model_auto_compact_token_limit` so compaction lands at the limit. This is the predecessor's window-sizing math, ported exactly (`runtimes.md` §3.3). With no limit, it passes neither.
- **Claude** refreshes (handoff, then `/clear`, then resume) when the transcript crosses the limit (`runtimes.md` §9).
- Window resolution uses the exact session's runtime observation first, then the roster/config, then the adapter's assumption. Claude reports `context_window.context_window_size` through its per-unit statusline; this works with the runtime default model and adopted sessions without an extended-window suffix. Codex reports its usable window in token-count events (normalized to the full window by the adapter).
- Adoption and resume re-resolve the window. Derived limits retain their percentage and are recalculated; explicit token limits retain their value when valid and are clamped when above the new ceiling. Reconciliation does not initiate a refresh. A corrected 1M window with a derived 70% limit becomes 700000 before the next automatic refresh check.
- A resolved token count with `ctx_limit_source` is saved policy, not a new flag. Percentages supplied by the operator or config are also retained as `derived:<pct>%`; absolute inputs retain their explicit, environment or config source. In-place adoption records the same policy as reparenting. Reparent, restart and history resume preserve its source. Moves retain explicit limits or derived percentages while re-resolving destination defaults (moves.md §11.7). Resumable specs can carry an optional `context_snapshot` for the same session; fresh sessions and model overrides discard it.
- Both tick modes reconcile context metadata without typing, refreshing or restarting for that reconciliation. Legacy records with neither a limit nor a source acquire the configured policy. Legacy numeric limits marked `explicit` (or missing provenance) are ambiguous and remain unchanged: the value matching an assumed window or the unit being adopted does not prove that the operator never chose it. They are not silently converted to percentages.
- Both tick modes and status frames reconcile a running unit's `derived:*` limit with its best known window, including observations received after reparent adoption. Observation reconciliation preserves explicit limits even when a smaller window would no longer admit them; validation/clamping at an explicit set or restart remains separate. A smaller derived limit below current usage does not send a handoff, clear, compact or restart: automatic handoff refresh waits for the next ordinary Stop-hook check, with the existing cooldown rules. Tick skips reconciliation in dry runs and for units fenced by a move or active refresh phase.
- Results are recorded in unit state as `{model, effort, ctx_window, window_source, ctx_limit, sources: {model: "config:models.codex.lane", effort: "tier:best", ctx_limit: "derived:70%"}}`. Status shows them as `model`, `effort`, `model_source`, `model_warning`, `ctx_tokens`, `ctx_window`, `window_source`, `ctx_limit` and `ctx_limit_source`.

**Validation.**
- **Effort** not in the resolved model's list → exit 2 `invalid_effort`, listing the valid values. When the model isn't in the roster, effort is checked against the runtime's general list instead.
- **`ctx_limit`** must be at least 50,000 tokens.
  - Claude: at most the window.
  - Codex: at most `max_window × compact_pct − 30000`.
  - Out of range → exit 2 `invalid_ctx_limit`, with the valid range.
  - `set --ctx-limit` uses the resolved session window, including in dry runs. Unknown windows reject percentages with a hint to wait for an observation or configure `models.<rt>.windows.<model>`. Absolute limits with an unknown window are accepted with a `model_unverified` warning that the ceiling could not be checked. A rejected value against an assumed window also explains how to supply a measured/configured window.
- **Input formats** for `--ctx-limit`, `AIRSHIP_CTX_LIMIT` and `models ctx`: `350k`, `350000`, `70%` or `0.7`. A percentage applies to the resolved window.
- **Unknown model.** A model missing from the roster is **used anyway**, so the CLI can accept or reject it, and is flagged `model_warning: "<id> not in codex roster (fetched <t>)"` in status and `doctor`. `config set` returns the same text in `warnings[]` with exit 0. airship never substitutes a model silently.

### 7.3 Roster (what the pickers offer)

`runtimes.md` owns discovery. In summary:
- **Codex:** `codex debug models`, falling back to `~/.codex/models_cache.json`. This gives each model's id, label, window, efforts and default effort.
- **Claude:** no listing exists, so the roster merges four sources:
  - aliases parsed from `claude --help`;
  - `~/.claude/settings.json` and `$ANTHROPIC_MODEL`;
  - models observed in recent transcripts;
  - `models.claude.extra`.
- **Claude roster windows:** `models.claude.windows[id]`, else 1,000,000 for ids ending in `[1m]` (`window_source: "id"`), else 200,000 (`assumed`). Per-unit observations take precedence without changing other sessions' roster windows.
- The roster is cached in the service roster cache for 10 minutes. `--refresh` forces a fetch.

### 7.4 Commands

```
airship models ls [--runtime claude|codex] [--host ID|all] [--all] [--refresh] [--json]
airship models defaults [--host ID] [--json]       # effective model/effort/ctx per runtime × role, with sources
airship models use <claude|codex> <model|default> [--role R] [--tier T] [--effort E] [--host ID]
airship models ctx <claude|codex> <N|PCT%|auto> [--host ID]
airship config get [KEY] [--resolved] [--host ID] [--json]
airship config set KEY VALUE [--host ID]           # VALUE parsed as JSON, else taken as a string
airship config unset KEY [--host ID]
airship config push [--host ID|all]
airship config validate [--json]
airship set <unit> [--model M] [--effort E] [--ctx-limit N] [--apply next-restart|idle|now]
```

- `models use` and `models ctx` are shorthand for `config set`:
  - `models use codex <m> --role lane` sets `models.codex.lane.model`;
  - `--tier T` sets `tiers.T.codex.model`;
  - `default` as the model sets `null` (inherit the next non-null value in §7.2);
  - `models ctx claude 60%` sets `context.claude.limit_pct = 60` and clears `limit`;
  - `auto` clears `limit` and restores the built-in percentage (Claude 70 %, Codex null for native compaction).
- `--host ID` writes the `hosts.<ID>` overlay.
- Changing a default never restarts anything.
- `set <unit>` changes one live unit:
  - `--ctx-limit` applies immediately for Claude, because the Stop hook reads unit state;
  - Codex needs a restart for a new limit;
  - `--model` and `--effort` restart the unit on the same session id per `--apply` (default `idle`);
  - the output says what applies when.
- The app's Settings → Models pane, the create-form chip and the unit "Model & context…" popover all call these commands (`app.md`).

---

## 8. Files outside AIRSHIP_HOME, and uninstall

Reverse-DNS service labels use `party.airship.*`; the Mac app bundle id is
`party.airship.app` and its tmux helper label is `party.airship.app.tmux`.
The tracked host service owns tick scheduling; init does not install periodic CLI tick jobs.
Host service and independent tmux ownership are separate. Service-manager definitions must not
kill tmux or units during service stop/restart/upgrade. Rehosting a running tmux server remains
deferred with rehost_pending/services_pending diagnostics; preserve authentication bootstrap.
Edited owned definitions block replacement with a remedy; unrelated services remain untouched.
`init --no-scheduler` suppresses native registration/start/removal and is preserved by bare init
or deploy until explicit --scheduler. Fresh native initialization acquires the same owner lock and writer as the foreground service,
publishes bundled framework files and configuration through recoverable installation intents,
and closes that writer before requesting service startup through an injected manager. Native
manager implementations refuse test mutations before publication. Independent tmux definitions
use the same explicit socket selected for that home; registration is deferred while an existing
server is running. Repeated initialization retains the
persisted scheduler choice and preserves edited framework and service files.
Foreground service run installs nothing. Test mode refuses
all native manager mutation before effects, even with temporary HOME; managers are injected.
Offline migration additionally refuses existing legacy scheduler entries, helpers, live runtimes,
active moves and uncertain deliveries; service.md §8 owns cutover and the enabling rollback barrier.

The shell installer detects an existing worker (`host.json` without `config.json`) and
uses `init --host-mode` to upgrade its local files and services. That mode requires pushed
settings and preserves framework and permission policy. A plain `init` or an attempt to
change these settings on a worker still requires the controller.

Everything airship owns lives under `AIRSHIP_HOME`, with the exceptions below. Each one has a durable effect intent and authoritative SQLite install record; `install.json` is the compatibility manifest for import/export. `init` and `host deploy` print the list, `doctor` verifies it, and `uninstall` reverses it.

### 8.1 What is written outside, and why

| Path | When | Why | Uninstall action |
|---|---|---|---|
| macOS: `~/Library/LaunchAgents/party.airship.service.plist` | init unless --no-scheduler | Host service; independent of tmux owner | stop verified service, remove unchanged owned definition |
| Linux: `~/.config/systemd/user/airship.service` | same | Host service with unit-preserving stop policy | disable verified service, remove unchanged owned definition |
| Platforms without a supported user service manager | explicit service run | Foreground service; no cron daemon emulation | stop verified service only |
| macOS, CLI only: `~/Library/LaunchAgents/party.airship.tmux.plist` | `init` (unless `--no-scheduler`) | Keeps `tmux -L airship -D` owned by a stable parent, so privacy grants stick (`tmux-and-decisions.md`) | bootout, delete |
| Linux: `~/.config/systemd/user/airship-tmux.service` | `init` | same, for hosts without a GUI | disable, delete |
| macOS with the app: `~/Library/LaunchAgents/<AIRSHIP_BUNDLE_ID>.tmux.plist` | the app's first run (`server rehost app`) | the app hosts the tmux server | bootout, delete (the CLI removes it if it is listed in `install.json`) |
| `~/.terminfo/` compiled `xterm-ghostty` entry | `init`, `host deploy`, including `--no-scheduler` | Embedded terminal capabilities; compile bundled source with `tic -x` if available | delete recorded files only if their digests match; remove empty directories airship created |
| `~/.claude.json` → `projects["<path>"].hasTrustDialogAccepted` | `start`, `lane` and move import, for directories airship itself launches in | Lets a headless Claude start without stopping at the folder-trust dialog | reset to `false` **only** for entries airship flipped from unset or false, and only if they are still `true` |
| `~/.claude/skills/airship/` | `skill install --claude` | The airship skill for Claude sessions | delete if its digest is unchanged; otherwise keep and report |
| The Codex skill location (settled by spike 7, `testing.md` §9) | `skill install --codex` | same, for Codex | same |
| `~/.local/bin/airship` (symlink to `$AIRSHIP_HOME/bin/airship`) | `install.sh`, only if `~/.local/bin` exists and is on PATH | Puts the CLI on PATH. Shell rc files are **never** edited; otherwise install prints the PATH line to add. | delete if it is still that symlink |
| In user repos: linked-worktree metadata (`.git/worktrees/<name>`), branches `airship/*`, refs `refs/airship/*` | worktree creation, moves (backup and upstream refs) | Owned worktrees and move safety | see §8.2 |
| `$CLAUDE_CONFIG_DIR` or `~/.claude/projects/<slug>/…`, and `$CODEX_HOME` or `~/.codex/sessions/…` plus `session_index.jsonl` lines | move import on the destination | Carried session transcripts, so the runtime can resume them | **kept**: these are the user's conversations |
| ssh ControlMaster sockets: `$AIRSHIP_HOME/run/cm-%C`, falling back to `${TMPDIR:-/tmp}/airship-$UID/cm-%C` when that path exceeds 100 bytes | any remote call | Connection reuse | closed with `ssh -O exit`; the directory is removed |
| tmux socket `${TMUX_TMPDIR:-/tmp}/tmux-$UID/airship` | `server ensure` | the airship tmux server | `kill-server` on the airship socket only |

**Never written:** `~/.claude/settings.json` (hooks are passed per session with `--settings <unit dir>/settings.json`), `~/.codex/config.toml` (overrides are passed as `-c` flags), `~/.ssh/config`, shell rc files, the user's default tmux server (read-only unless a pane is adopted; see `tmux-and-decisions.md`), anything needing sudo. `doctor` reports what an admin must do instead, for example `loginctl enable-linger`.

`~/.claude.json` writes are a read-modify-write of the `projects` key only. If the file's mtime changes during the write, airship re-reads and retries up to 3 times. A file it cannot parse is never rewritten; the start then reports `blocked.kind: "trust"` instead.
Airship records one entry per project key: the real launch directory and, when different, its
trust root (the repository root, or the main checkout root for a linked worktree sharing its
`.git` directory). See `runtimes.md` §3.2–3.3.

Terminfo compilation is optional: missing `tic` or compilation failure skips installation.
The compiler runs in a temporary directory, then airship publishes and records individual
compiled files in the platform’s character or hexadecimal directory under `~/.terminfo`.
Pre-existing unowned entries, symlinks and edited owned entries are preserved.

Compatibility `install.json` export shape (SQLite is authoritative):
```json
{"version": 1, "host": "box-a", "outside": [
  {"kind": "launchd", "path": "~/Library/LaunchAgents/party.airship.service.plist", "label": "party.airship.service", "written_at": 1792000000},
  {"kind": "claude_trust", "path": "~/.claude.json", "key": "/path/to/project", "previous": null},
  {"kind": "skill", "path": "~/.claude/skills/airship", "digest": "sha256:…"},
  {"kind": "symlink", "path": "~/.local/bin/airship", "target": "~/.airship/bin/airship"}]}
```

### 8.2 Uninstall

Native uninstall persists maintenance intent and individual removal receipts through the service
writer before final cleanup. Admission and periodic mutation stop during this maintenance. The
process drains clients and jobs and closes the writer and its owner lock. The maintenance
caller acquires that same exclusive home lock, verifies the committed plan and original home
and executable-directory identities, unregisters unchanged owned definitions, and finishes cleanup.
The preparation response is not completion proof; only the maintenance result reports completed. A retained database fences a new
foreground service until explicit initialization clears maintenance. Completed data retention records
completion after directory cleanup and checkpoints the retained database into a standalone journal
mode so subsequent offline caller verification requires no shared-memory creation. Unchanged terminfo entries
are removed individually; edited entries remain. The maintenance caller has independent lifetime from the registered host service. Worktree and
move directories containing retained artifacts are preserved conservatively and reported. Until
repository reachability and worktree relocation are verified, retained directories stay at their
original paths; all other home entries are removed when data retention was not requested.

```
airship uninstall [--host ID|all] [--keep-data] [--stop-units] [--dry-run] [--json]
```

Operator only (`agent_safe: false`): exit 6 `operator_only` when the caller resolves to a unit (inside a managed or adopted pane, or a process descended from one). From a plain shell it runs directly; there is no `--operator` flag. It never prompts. `--dry-run` returns the full plan and changes nothing.

Steps on each host, in order:
1. **Live units.** If any exist and `--stop-units` is absent → exit 6 `units_running`, listing them. With `--stop-units`, each unit is stopped and archived to history (session ids kept).
2. **Moves.** If any move is not terminal → exit 13 `move_in_progress`, with the move ids and `airship move resume|rollback` hints. This is never overridden.
3. **tmux.** Stop only the verified owned server through its explicit socket after unit/move checks; never a foreign server. An installation without live units or tracked tmux registration can be removed when tmux is unavailable; otherwise verification requires tmux.
4. **Services.** Stop the verified host service, preserve ownership through final uninstall maintenance, and remove unchanged tracked host/tmux definitions. Legacy scheduler entries are removed only when recorded and unchanged; never mutate unrelated services.
5. **Other recorded files.** Reverse every remaining `install.json` entry per the table in §8.1. An entry whose current state no longer matches what airship wrote is kept and reported, never forced.
6. **Worktrees under `worktree_root`.**
   - Removed with `git worktree remove` only if clean, with no commits missing from every remote branch, and not checked out by a non-airship pane.
   - Otherwise kept, listed with the reason (`dirty`, `unpushed`, `in use`).
7. **Refs.**
   - A `refs/airship/*` ref is deleted only when its commit is reachable from another ref.
   - `airship/*` branches are deleted only when airship created them, they are merged or present on a remote, and no worktree has them checked out.
   - Anything else is kept and reported.
8. **AIRSHIP_HOME.**
   - Without `--keep-data`: delete `AIRSHIP_HOME` (kept worktrees are first moved to `~/airship-kept-<host>-<ts>/` and listed).
   - With `--keep-data`: remove only `bin/`, `lib/` and `run/`. Config, SQLite DB/WAL, decisions, history, worktrees and audit stay. Retain the stable ownership lock until teardown closes all writers.

**Hosts.**
- `--host all` uninstalls each worker over ssh first, then the controller.
- A host that can't be reached is reported under `unreachable` (exit 8), and the controller keeps its inventory entry so the uninstall can be retried.
- If a later worker or the controller fails, or Ctrl-C interrupts the command, completed workers are removed from the retained controller inventory so a retry does not call their removed CLI. Failed and unattempted workers stay in the inventory.
- `host rm <id> --uninstall` is the single-host form.

Result:
```json
{"hosts": {"box-a": {"removed": ["~/Library/LaunchAgents/party.airship.service.plist", "…"],
                     "kept": [{"path": "~/.airship/worktrees/app/fix-login", "reason": "dirty",
                               "moved_to": "~/airship-kept-box-a-1792000900/fix-login"}],
                     "stopped_units": ["planner"]}},
 "unreachable": []}
```

The e2e gate asserts that after `uninstall` on a fresh harness host, none of the §8.1 paths remains and nothing outside them changed (a snapshot of `$HOME` taken before and after, minus kept session transcripts).

---

## 9. Errors (config-specific codes)

| Exit | `error.code` | When |
|---|---|---|
| 2 | `config_invalid` | config.json does not parse or validate |
| 2 | `config_version` | the config `version` major is newer than this CLI supports |
| 2 | `unknown_key`, `invalid_value` | `config set` |
| 2 | `confirmation_required` | a looser permission mode without the exact phrase |
| 2 | `invalid_effort`, `invalid_ctx_limit` | §7.2 |
| 6 | `operator_only` | a permission change or `uninstall` from a managed pane |
| 6 | `protected_key` | `config set|unset hosts.*.permissions…`, for every caller |
| 6 | `not_controller` | a config-changing command on a worker |
| 6 | `permissions_exceed_host`, `needs_unattended` | §6.1 |
| 6 | `version_skew` | a push to an older host |
| 6 | `host_has_units`, `units_running` | `host rm`, `uninstall` |
| 13 | `move_in_progress` | `uninstall` while a move is not terminal |
| 8 | `partial` | a push or uninstall where some host was unreachable (`details.stale` / `details.unreachable`) |

---

## 10. Tests (part of the e2e gate)

- Schema: the example in §2 validates. Every default in §3 and §4 equals `config get --resolved` on an empty home. Unknown keys warn on load, and `config set` on one exits 2.
- Precedence: a table-driven test over the model, effort and ctx_limit chains (§7.2), including host overlays, tier overlays, unit state stickiness, and re-resolution on a move.
- Push: `host set` updates every host's `inventory`. With an unreachable host the command exits 8, that host is marked `stale`, and the host keeps enforcing its old mode. `config push` after a hand edit applies it, and a hand-edited permission mode is recorded as `file-edit` with one notification. A worker refuses config writes (`not_controller`).
- Permissions:
  - no `--confirm` → exit 2 and config unchanged;
  - a phrase naming the wrong host is refused;
  - a managed pane gets `operator_only`;
  - `config set hosts.x.permissions` is refused;
  - stricter changes with `--apply idle` restart only after idle, on the same session id;
  - looser changes leave running units alone with `pending` set;
  - env cannot set a mode;
  - a user's own `defaultMode` set to bypass is overridden in `ask`.
- Models:
  - an empty config passes no model or effort flags;
  - an invalid effort exits 2;
  - a missing model warns and launches unchanged;
  - `ctx_limit` is derived at 70% of the window and at an `[1m]` window;
  - Codex window sizing matches the ported predecessor math;
  - `models use`/`models ctx` write the documented keys.
- Uninstall: the before and after `$HOME` snapshot (§8.2); a dirty worktree is kept; an edited skill is kept; a pre-existing Claude trust entry is left alone.

## 9. OpenAI-compatible providers

`providers` maps operator-chosen ids to `{id,name,base_url,wire_api,headers,models}`.
Ids contain lowercase letters, digits and hyphens (1–32 characters). `wire_api`
defaults to `responses`; `chat` is also a configuration value. `models` is a list
of manual model ids. Every field is nonsecret. Unknown provider record fields,
credential headers, URL credentials, URL query strings and fragments are rejected.
HTTP and HTTPS are accepted, including local servers and self-hosted gateways.
Use HTTPS for endpoints reached over an untrusted network.

`providers add ID --name NAME --base-url URL [--wire-api responses|chat]
[--model MODEL]... [--header NAME=VALUE]... [--stdin] [--host H]` writes metadata
on the controller and uses the existing config push. Without `--host`, the record
is global; with it, the record is a host overlay. `--stdin` stores the API key on
that one selected host (the local host by default). No key is pushed with config.
`providers key ID --stdin --host H` sets or rotates a host key; `--remove` deletes it.
These writes and provider removal are operator-only. `add` can omit `--stdin` to
configure metadata before supplying a host key. Dry runs never read a key or write.

The native engine stores host-local keys in `secrets/<id>.key` on every supported
platform (0600, directory 0700). The service writer owns atomic replacement and removal,
with file and directory fsync. Reads open the directory and key without following
symlinks, require matching ownership, one regular-file link and exact permissions,
and bound key reads to 8192 bytes. Native Keychain integration is optional future work.
Credential-store failures return generic errors without filesystem diagnostics.
Known keys are redacted in shared text/JSON writes, Airship logs and envelopes.

`providers ls` reads metadata, model sources and `key_present` on its target host.
`providers models ID` lists manual and cached fetched models. Only `--refresh`
fetches `GET <base_url>/models` and updates the service provider-model cache; manual
entries survive refreshes. Cached models are ignored if the endpoint URL changes.
`providers test ID` makes exactly one GET of the same endpoint, without updating
the model cache or generating tokens. Both use a ten-second timeout, a 2 MiB
response cap and no redirects, retries or response-body diagnostics. Native HTTPS uses
Rust TLS with the system PEM CA bundle (`/etc/ssl/cert.pem`, then
`/etc/ssl/certs/ca-certificates.crt`); missing or invalid trust roots fail closed. No status,
roster read, launch or dry run contacts the provider. Extra headers are nonsecret
metadata only; authentication uses the host-local key.

`start` and `lane` accept `--provider ID --model MODEL`. Framework role records
accept `provider` and `model`. Role/default model config and `models use` also
accept a provider alongside the model. `set --provider ID` changes it at restart;
an empty provider value selects the runtime's own provider. Resolution keeps model
ids distinct by provider, passes manual/unknown models unchanged, and does not
borrow a native model's context window or tier effort for a custom endpoint.

Codex uses per-session `-c` overrides for provider name, URL, env key, wire API,
nonsecret headers and `requires_openai_auth=false`; global runtime config is never
edited. Current Codex supports Responses only. Chat-only records can be tested
and listed but launch returns `provider_unsupported` with a gateway remedy.
The stub accepts both wire APIs without credentials or network calls for tests.
Other runtimes refuse custom providers through the capability check.

Keys reach a runtime only through an environment variable resolved by the internal
Airship execution helper at launch. Unit specs/state/history and move manifests
carry provider ids, never keys. Move preflight requires destination metadata and a
host-local key, rejects different endpoint settings, and never transfers secrets.
A provider used by a managed unit cannot be removed. Global removal checks every
inventory host; only the selected host's key is deleted. Keys retained on other
hosts can be removed explicitly with `providers key ID --remove --host H`.

Linux credential reads open the private secrets directory, then the key relative to that descriptor with `O_NOFOLLOW | O_NONBLOCK`. `fstat` requires a regular file owned by this user with exactly 0600, before a bounded read. Shared redaction covers decoded JSON values and common JSON-escaped, URL-encoded, HTML-escaped, base64 and hexadecimal forms before exec output or diagnostics reach disk. The execution helper accepts only the exact unit/provider/runtime launch saved by Airship, with a matching launch generation; runner steps must be unfinished.

Unit launchers clear inherited transport forwarding identity before invoking the local provider executor, including starts requested through a remote host. The saved launch generation remains authoritative.

## 11. Service-owned configuration and offline upgrade

Commands in this document are clients of the single service writer. Mutable JSON/cache paths
in frozen legacy fixtures are importer inputs; they are not native storage authorities.
Filesystem effects and SQLite commits use durable intents/receipts, not an assumed atomic
cross-filesystem transaction. Exported installation records retain the documented compatibility
shape and digest-based ownership protections. Service.md §§5–8 owns lifecycle, transactions,
migration prerequisites and downgrade refusal. After offline Rust acceptance, restart stopped
units only on their same native session IDs. No unknown legacy delivery is imported as pending.

Native config publication stores the originating request key, file preimage digest, replacement bytes and a receipt in the service writer. Startup and an explicit retry reconcile the same publication; a different request refuses while an intent remains unfinished. A changed preimage is preserved and reported rather than overwritten. Local push validates and publishes host.json through the same ownership boundary. Until authenticated remote publication is composed, explicit remote push refuses with not_implemented; config edits retain remote digests as stale and report partial after saving the controller document. Permission-mode changes through a hand-edited document refuse until audited policy application is available.

Native inventory capacity edits use the same publication transaction. Remote additions retain their inventory entry and return partial while deployment is unavailable. Forced removal forgets an entry and its stale-push record; removal without force refuses until remote live-unit enumeration is composed. Adding a worker to a controller still named local refuses until the controller migration transition is available.

### Recovery checkpoints

`checkpoints` is an explicit opt-in object, supported globally or in a host overlay:
`{"enabled":false,"units":[],"pull_hosts":[],"interval_seconds":300}`. List local unit names
in `units` and enrolled source host IDs in `pull_hosts`; a controller retaining peer copies
must opt in independently. A service considers at most four local unit names and eight peers
per pass. Capture cadence is clamped to 60–86400 seconds; the worker checks every 60 seconds.
An explicit `checkpoint capture UNIT --operator` is a one-time opt-in independent of the timer.
For example, `config set checkpoints '{"enabled":true,"units":["work"],"pull_hosts":[]}'`
enables local work capture. On the recovery controller, set `pull_hosts` to the source inventory
IDs and keep `units` empty if no local work needs capture. Push host overlays using the normal
config publication path. Nothing is replicated by default. Checkpoints include repository
content and history; review ignore rules and secrets before opting in. The complete exclusions,
bounds, consistency limits and recovery contract are in service.md.
