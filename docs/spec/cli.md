# CLI

This is the complete `airship` command surface: the command tree, every flag, the JSON envelope, exit codes, the output shape of each read command, and the rules that decide who may call what.

The native command table in `airship-protocol::catalog` is the single source for clap parsing, `help`, `commands --json`, `guide` and generated `docs/cli.md`. The frozen legacy catalog and drift tests remain temporary reference checks until replaced; they do not authorize new Python features.

Related specs: `00-architecture.md` (processes, transport), `config.md` (keys that commands read and write, permission modes), `runtimes.md` (adapter behaviour behind `start`/`send`/`hook`), `frameworks.md` (roles, `lane <role>`, `exec`), `moves.md` (move protocol, check catalogue), `tmux-and-decisions.md` (servers, adopt, inbox delivery, tick, notifications), `app.md` (which commands the app calls), `testing.md`.

This doc and `00-architecture.md` are the authorities for command names, flags, exit codes, `error.code` strings and JSON field names; the other specs follow them.

---

## 1. Conventions

### 1.1 Invocation

- `airship --version` is an alias for `airship version`; both accept `--json`.
- One native executable: `~/.airship/bin/airship`; service, bridge, built-in framework and later supervisor are modes of that executable. The legacy Python invocation is a temporary isolated reference removed at final cutover.
- Local operations use the host service; remote operations use origin-service verified delegation through existing SSH aliases/ControlMaster and TLS inside stdio. See [service.md](service.md) §§3–5. A forwarded call never forwards/fans out again except the scoped plain doctor peer probe. Raw SSH privileged invocations are unverified, with no legacy environment-authority fallback. Argument values retain their exact text.
- **Nothing prompts.** No command reads stdin unless a flag asks it to (`--stdin`, `--file -`, `--follow`, `hook`, `_move recv`, `_upload`). `attach` is the only interactive command. Every place that would need a human is either an exit code with a hint, or a decision in the inbox.

### 1.2 Names and targets

| Thing | Syntax | Rule |
|---|---|---|
| Host id | `box-a` | `^[a-z0-9][a-z0-9-]{0,31}$`. `all` and `auto` are reserved; `local` is the unconfigured placeholder and cannot be added as a worker. Initialization persists a machine-derived controller name. |
| Unit name | `planner`, `build-42` | `^[A-Za-z0-9][A-Za-z0-9_-]{0,39}$`, unique per host across roles. Reserved: `all auto local check ls show wait resume cancel rollback run stop reap`. |
| Unit target | `[host:]name` | `box-a:planner`. Without a host, the local host is tried first, then every host; more than one match exits 9. |
| Pane target (`other` row) | `[host:]server:%pane` | `default:%7`, `box-a:default:%7`. Anything whose last segment starts with `%` is a pane. |
| Decision id | `d-<12 hex>` | `d-7f3a2c91be04`. Unique across hosts. |
| Move id | `mv-<UTC yyyymmddThhmmss>-<unit[:32]>-<4 hex>` | see `moves.md`. |
| History id | `h-<12 hex>` | |

Managed unit targets also accept immutable unit IDs, with the same optional host prefix. An exact
ID takes precedence over every display name. Closed IDs retain that ownership: commands that
require an active unit refuse them instead of falling back to another unit named after the ID.
Retained reads may inspect the original closed unit by its ID.

### 1.3 Output modes

- **Text mode** (default): human output on stdout; progress, warnings and errors on stderr.
- **JSON mode** (`--json`, or `AIRSHIP_JSON=1`): stdout carries only JSON — exactly one envelope (§2), preceded by event lines for streaming commands. Human progress still goes to stderr, so `2>/dev/null` gives clean JSON.
- Text output is not a contract and may change. JSON output is versioned by `schema` (§2.4).

### 1.4 Global flags

Accepted by every command (the catalog marks the few where one is meaningless; passing it there is a usage error).

| Flag | Meaning |
|---|---|
| `--json` | JSON mode. |
| `--host ID\|auto\|all` | Where to run. `auto` is placement (only on commands that start units). `all` fans out in parallel and returns partial results (exit 8). Default: the host named in the target, else local. |
| `--dry-run` | On write commands: validate, resolve and plan, then return the plan without changing anything. Read commands reject it. |
| `-q`, `--quiet` | Text mode: print only the essential line (an id, a target). |
| `-v`, `--verbose` | Text mode: include passing checks, sources and timings. |

### 1.5 Environment

| Variable | Effect |
|---|---|
| `AIRSHIP_HOME` | State root (default `~/.airship`). |
| `AIRSHIP_JSON=1` | JSON mode by default. |
| `AIRSHIP_UNIT` | Set by airship in every pane it launches. A launch hint for caller identity (§4.1); never trusted alone for operator checks. |
| `AIRSHIP_FORWARDED=1` | Compatibility routing hint only; cannot authenticate delegation or caller authority. Forwarding limits are enforced by service scope. |
| `AIRSHIP_CALLER` | Legacy caller hint only; ignored for granting authority. Verified service delegation owns policy, audit and asker identity (§4.4). |
| `AIRSHIP_CLIENT` | `app` when the macOS app or mobile bridge spawned the call (default `cli`). Forwarded to remote hosts. Recorded in audit and `answered_by`; an `app` client reading `status` submits a service app-seen observation (desktop-notification rule, `tmux-and-decisions.md` §5.2). |
| `AIRSHIP_TMUX_SOCKET` | Override the managed socket name (test harnesses, or a second install on one machine). |
| `AIRSHIP_TEST_NO_SERVICES=1` | Refuses scheduler/service registration and removal; deploy initializes with `--no-scheduler`. The harness preserves this even when runtime-test flags are cleared. |
| `AIRSHIP_TEST=1` | Enables the `stub` runtime and the test seams (`AIRSHIP_MOVE_FAULT`, `AIRSHIP_TICK_NOW`); disables native service registration. Never set in production. |

Config-shaped overrides (`AIRSHIP_MOVE_<KEY>`, `AIRSHIP_CTX_LIMIT`, …) are listed in `config.md`.

---

## 2. JSON envelope

### 2.1 Success

```json
{"schema":"airship/v1","ok":true,"command":"start","host":"box-a",
 "data":{"unit":{"id":"box-a:planner","name":"planner"}},
 "warnings":[{"code":"model_unverified","message":"<model> is not in the codex roster on box-a","hint":"airship models ls --host box-a --refresh"}]}
```

### 2.2 Failure

```json
{"schema":"airship/v1","ok":false,"command":"send","host":"box-a",
 "error":{"kind":"not_ready","code":"draft_in_input","message":"planner has unsent text in its input box",
          "hint":"retry later, or pass --queue to deliver at its next ready point","details":{"unit":"box-a:planner"}},
 "data":null,"warnings":[]}
```

### 2.3 Rules

| Field | Rule |
|---|---|
| `schema` | Always `airship/v1` in this major version. |
| `ok` | `true` exactly when the exit code is 0. |
| `command` | The catalog path joined by spaces: `"move check"`, `"host set"`. |
| `host` | The host that executed the command. For fan-out and controller commands (`status --host all`, `move`, `evacuate`), the invoking host. |
| `data` | The command's result. Present on success. On failure it is `null`, except where useful data exists: `partial` (exit 8), doctor reports (exit 6 `requirement_missing`), framework validation reports (exit 14 `framework_checks_failed`), wait timeouts (exit 5 `timeout` or `not_answered`), and move outcomes (exits 10–13). |
| `error` | Present only when `ok` is false: `{kind, code, message, hint, details}`. `kind` maps 1:1 to the exit code (§3.1); `code` is the specific machine string (§3.2). `hint` is one copyable next step or `null`. |
| `warnings` | Always present (possibly empty): `[{code, message, hint}]`. Framework-missing, degraded permission modes, unverified models, clamped efforts and stale policy all appear here, never only on stderr. |

Every field in `data` is optional to readers: clients (the app, `Model.swift`) must tolerate missing fields and unknown extra fields.

### 2.4 Streaming commands

`move`, `evacuate`, `status --watch`, `tour`, `adopt --wait`, `wait`, `move wait`, `transcript --follow` and `mobile serve` emit progress in JSON mode as **one event line per step**, then the final envelope:

```json
{"schema":"airship/v1","command":"move","host":"studio","event":{"ts":1792000041,"type":"phase","phase":"transfer","host":"box-a","msg":"1.8 MB"}}
{"schema":"airship/v1","command":"move","host":"studio","event":{"ts":1792000050,"type":"phase","phase":"verify","host":"box-b","msg":""}}
{"schema":"airship/v1","ok":true,"command":"move","host":"studio","data":{"move_id":"mv-…","outcome":"moved"},"warnings":[]}
```

- A line without `ok` is an event; the line with `ok` is final and is always last.
- Move `phase` values are the driver phase names in `moves.md` §4.1 (`preflight reserve quiesce freeze snapshot transfer prepare fence start verify go release finalize`); display labels are the app's business.
- `status --watch` emits one event per host and never ends on its own (no final envelope until it is killed or fails):
  - `{"type":"host","host":"box-a","ts":…,"data":<one status.hosts[] object>}`, a full frame sent only when that host's status changed;
  - `{"type":"host_beat","host":"box-a","ts":…}` when nothing changed;
  - `{"type":"host_error","host":"box-a","ts":…,"error":{"code","message","hint"}}` for an unreachable or failing host.

  On the controller it keeps one long-lived authenticated service-bridge stream per remote host. A line `refresh` on its stdin forces an immediate frame from every host; EOF on stdin is ignored.
- Event `type` values: `phase`, `log`, `check`, `host`, `host_beat`, `host_error`, `unit` (evacuate per-unit result), `waiting`, `transcript`, `transcript_reset`.

### 2.5 Version skew

A controller that receives a remote envelope with a different `schema` major exits 6 `version_skew` with hint `airship host deploy <id>`. Minor additions never change `schema`.

---

## 3. Exit codes

### 3.1 Table

| Exit | `error.kind` | Meaning | Retry? |
|---|---|---|---|
| 0 | — | ok | — |
| 1 | `internal` | Bug or unexpected environment failure. Details carry the log path. | no; report |
| 2 | `usage` | Bad flags or values, missing confirmation phrase, invalid effort or ctx limit, field too long, no TTY for `attach`. | fix the call |
| 3 | `no_capacity` | No host can take the unit now. `details.hosts` gives a reason per host; a single-host refusal gives `details.host`, `reason`, `slots` and `used`, and its hint names the `host set --slots` remedy. Nothing was changed. | later, another host, or raise the limit |
| 4 | `not_found` | Unit, host, pane, decision, move or history id does not exist. | no |
| 5 | `not_ready` | Busy, dialog open, draft in input, not running, submit not confirmed, unit leased by a move, decision moving, wait timeout, move cancelled. An unconfirmed dialog may have received its one Enter; inspect before acting again. | yes, except uncertain delivery: inspect Terminal |
| 6 | `refused` | Policy said no: operator-only, lane asking, ask cap, answer forgery, unmanaged pane, permission exceeds host, role needs Full Access, role not accepted by host, move preflight fail, version skew. | only after the remedy |
| 7 | `unreachable` | A host could not be reached (before any change). | yes |
| 8 | `partial` | Fan-out or multi-target command where some hosts or units failed. `data` holds what succeeded; `error.details` lists failures. Also config pushes that left hosts stale, and evacuate with mixed results. | the failed part |
| 9 | `ambiguous` | A target matched more than one unit or host. `details.matches` lists them. | qualify the target |
| 10 | `rolled_back` | Move failed before commit; the unit is running on the source with work intact. `details.cause`: `transient` or `destination`. | `transient`: yes; `destination`: fix per hint |
| 11 | `frozen` | Move stopped with the unit running nowhere; work is intact on the source. `details.self_heal_at` is set when the source will roll itself back. | `airship move resume <id>` |
| 12 | `release_pending` | Move committed: the unit runs on the destination, source cleanup did not finish. Never roll back. | `airship move resume <id>` |
| 13 | `in_progress` | A move is still running (`move wait` timeout, or another driver holds the lease). | `airship move wait <id>` |
| 14 | `framework` | The configured framework is broken (missing, invalid, incompatible) and the command needs it, a framework hook failed, or `framework validate` found fails. | fix the framework |

Codes 10–13 are move terminal states; the unit's location for each is in §3.3. Exit codes are stable within `airship/v1`; new conditions get new `error.code` strings, never new meanings for existing exits.

### 3.2 `error.code` registry

Each code belongs to exactly one kind. Tests assert the mapping.

| Kind | Codes |
|---|---|
| `usage` | `bad_args`, `confirmation_required`, `operator_flag_required`, `as_required`, `invalid_effort`, `invalid_ctx_limit`, `invalid_name`, `invalid_ref`, `reserved_name`, `field_too_long`, `no_tty`, `unknown_key`, `invalid_value`, `role_requires_reparent`, `stub_disabled`, `config_invalid`, `config_version`, `upload_source_missing`, `invalid_provider`, `attachment_source_missing`, `attachment_type_unsupported`, `attachment_range_invalid`, `attachment_changed` |
| `not_found` | `unit_not_found`, `host_not_found`, `pane_not_found`, `decision_not_found`, `move_not_found`, `history_not_found`, `role_not_found`, `tier_not_found`, `runtime_not_installed`, `provider_not_found`, `queue_message_not_found` |
| `not_ready` | `busy`, `dialog_open`, `draft_in_input`, `not_running`, `not_submitted`, `runtime_observation_unavailable`, `starting`, `refreshing`, `unit_moving`, `decision_moving`, `idle_timeout`, `blocked_wait`, `move_cancelled`, `dialog_changed`, `dialog_closed`, `dialog_unconfirmed`, `dialog_unanswerable`, `timeout`, `not_answered`, `sign_in_changed`, `queue_changed`, `queue_delivering`, `interrupt_timeout`, `decision_delivery_unknown`, `decision_not_unknown` |
| `refused` | `operator_only`, `lane_cannot_ask`, `ask_cap`, `ask_cap_host`, `answer_forgery`, `outbox_full`, `not_managed`, `not_adoptable`, `permissions_exceed_host`, `needs_unattended`, `requirement_missing`, `role_refused`, `role_not_accepted`, `preflight_failed`, `single_host`, `past_freeze`, `nested_attach`, `protected_key`, `not_controller`, `version_skew`, `runtime_logged_out`, `exec_outside_runner`, `already_exists`, `worktree_in_use`, `already_answered`, `no_refresh_cap`, `host_has_units`, `units_running`, `upload_too_large`, `sign_in_unsupported`, `provider_unsupported`, `provider_key_missing`, `provider_secret_unavailable`, `provider_in_use`, `provider_request_failed`, `provider_unavailable`, `interrupt_unsupported`, `attachment_too_large`, `attachment_upload_failed`, `attachments_unsupported`, `attachment_images_unsupported`, `mobile_unauthorized`, `mobile_request_refused`, `mobile_token_invalid` |
| `no_capacity` | `no_capacity` |
| `unreachable` | `unreachable`, `mobile_outcome_unknown` |
| `partial` | `partial`, `stale_hosts` |
| `ambiguous` | `ambiguous` |
| `rolled_back` | `move_rolled_back` |
| `frozen` | `move_frozen` |
| `release_pending` | `move_release_pending` |
| `in_progress` | `move_in_progress`, `move_lease_held` |
| `framework` | `framework_missing`, `framework_invalid`, `framework_incompatible`, `framework_hook_failed`, `framework_checks_failed` |
| `internal` | `internal`, `not_implemented` |

Warning codes (in `warnings[]`; never change the exit code): `framework_missing`, `framework_invalid`, `framework_incompatible`, `framework_changed`, `repo_overlay_unpinned`, `model_unverified`, `effort_clamped`, `permissions_degraded` `hooks_unavailable`, `session_missing`, `adoption_remain_on_exit`, `adoption_wrapper`, `policy_stale`, `config_stale`, `as_ignored`, `unknown_config_key`.

Exit 14 means the framework itself is broken. A configured framework that is missing, invalid or incompatible exits 14 only on commands that need it (`lane <role>`, `--tier`, `framework use`); everywhere else airship runs with `none` semantics and adds a `framework_missing`/`framework_invalid`/`framework_incompatible` warning (`frameworks.md` §10). A hook crash or bad output exits 14 `framework_hook_failed`; `framework validate` with fails exits 14 `framework_checks_failed`. Under a deliberately chosen `none` nothing is broken: `lane <role>` exits 4 `role_not_found` and `--tier` exits 4 `tier_not_found`, each with a hint. A role hook that deliberately refuses exits 6 `role_refused` with the hook's own code in `details.framework_code`.

Native service additions. The native registry also contains these codes, each in exactly one kind. The frozen Python reference does not emit them; the native catalog owns their triggers (service.md, testing.md):

| Kind | Native codes |
|---|---|
| `not_found` | `operation_not_found` |
| `not_ready` | `service_stopping`, `queue_full`, `cursor_expired`, `resync_required`, `store_busy` |
| `refused` | `caller_unverified`, `delegation_invalid`, `idempotency_conflict`, `migration_required`, `migration_blocked`, `store_version`, `hook_interpreter_missing`, `content_too_large` |
| `unreachable` | `service_unavailable`, `operation_outcome_unknown` |

### 3.3 Move outcomes

| Exit | Outcome | Where the unit runs | Caller should |
|---|---|---|---|
| 0 | moved and released (or `--detach` accepted) | destination | — |
| 3 | no capacity; nothing touched | source | retry later or `--to auto` |
| 5 | not ready: idle-wait timeout (`idle_timeout`), a waited-on blocker that didn't clear (`blocked_wait`), cancelled (`move_cancelled`), unit leased (`unit_moving`); nothing touched | source | retry |
| 6 | refused by a preflight fail (`preflight_failed`, including a declared blocker without `--after-blockers`); `error.details.report` holds the full report | source | apply the remedy |
| 7 | destination unreachable before freeze; nothing touched | source | retry |
| 8 | partial (evacuate only) | mixed | read `data.units[]` |
| 10 | rolled back, work intact | source | per `details.cause` |
| 11 | frozen, work intact on source | nowhere | `move resume <id>` (tick retries); `move rollback <id> --dest-down=<host>` only if the destination is known dead |
| 12 | moved, release pending | destination | `move resume <id>`; never roll back |
| 13 | in progress | source or destination | `move wait <id>` |

`evacuate` exits 0 if every unit moved; otherwise 11 if any unit is frozen, else 12 if any release is pending, else 8. Each unit's own exit is in `data.units[].exit`.

Move failure envelope:

```json
{"schema":"airship/v1","ok":false,"command":"move","host":"studio",
 "error":{"kind":"frozen","code":"move_frozen","message":"fix-login is running nowhere: box-b could not be confirmed stopped",
  "hint":"airship move resume mv-20300101T101500-fix-login-a3f9",
  "details":{"move_id":"mv-20300101T101500-fix-login-a3f9","outcome":"frozen","failed_phase":"verify","source":"box-a","dest":"box-b",
             "source_state":"committing","dest_state":"unreachable","work":"intact on box-a (frozen)","self_heal_at":null,"next":"resume"}},
 "data":null,"warnings":[]}
```

---

## 4. Caller identity and outside callers

### 4.1 Who is calling

Every service command verifies OS peer UID/PID, native process start identity and managed/adopted process ancestry. Managed roots and launch generations come from authoritative service records and verified tmux panes. Revalidate before each mutation; a stale connection never becomes external. Complete local login/session ancestry with no managed root may establish a verified external caller within the application boundary. Incomplete proof fails closed with `caller_unverified` for operator/unit-specific/internal actions. The full evidence algorithm, macOS/Linux differences, descriptor limits and same-account limitations are owned by [service.md](service.md) §3.

Environment pane/unit/launch hints may narrow identity but cannot grant authority. Client JSON/PIDs/capabilities/operator claims are not proof; `--operator` is still an explicit intent flag. A managed caller remains managed with cleared hints or direct socket access. Only authenticated origin-service delegation carries remote caller identity (§4.4). Service-spawned framework/helper callbacks have restricted job authority and do not become operator by clearing environment.

`whoami` reports additive `verified:true|false`. Unverified callers may use bounded public reads but report `may.answer:false` and `may.change_permissions:false`; they do not receive ordinary external operator privileges. Public kind can remain `external` for compatibility with `verified:false`.

### 4.2 Rules

Every new unit launched by `start`, `lane <role>` or `lane run` records the verified initiating
unit as `parent`, regardless of caller role. External operator
launches record `parent: null`. Forwarding preserves the invoking caller identity;
state, `show` and status JSON expose the same parent. Framework resolvers cannot
override launch ancestry. `exec` runs inside an existing runner and creates no unit.

Any caller may start, send to and adopt units, and outside callers may ask with `--as`. Only the operator answers decisions; lanes never ask.

| Action | External caller | Inbox unit (orchestrator) | Lane | Other unit (agent) |
|---|---|---|---|---|
| Read commands (`status`, `ls`, `show`, `peek`, `decisions`, …) | yes | yes | yes | yes |
| `start`, `lane`, `send`, `adopt`, `stop`, `restart`, `move`, … (agent_safe writes) | yes | yes | yes | yes |
| `ask` without `--as` | usage `as_required` | yes; answer is typed into its pane | **refused** `lane_cannot_ask` | usage `as_required` (or start it with `--cap +inbox`) |
| `ask --as LABEL` | yes; answer by polling `decisions get --wait` | asks as itself; `--as` ignored with warning `as_ignored` | **refused** `lane_cannot_ask` | yes; answer by polling |
| `answer`, `dialog --choose` | only with `--operator` (else 2 `operator_flag_required`) | **refused** `operator_only` | **refused** | **refused** |
| Permission changes (`host set --permissions/--unattended`, `init`/`host add` with a non-`ask` mode) | only with the confirmation phrase when loosening | **refused** `operator_only` | **refused** | **refused** |
| `move rollback --dest-down`, `evacuate --when now`, `repo trust` | only with `--operator` | **refused** `operator_only` | **refused** | **refused** |
| `uninstall` | yes (no `--operator` needed) | **refused** `operator_only` | **refused** | **refused** |
| `config set/unset hosts.<id>.permissions…` | **refused** `protected_key` (use `host set`) | refused | refused | refused |

More rules:

- **Ask cap.** Each asker (a unit name, or an `--as` label) may have at most `decisions.max_open` open decisions (default 5). The next `ask` exits 6 `ask_cap`. The cap applies to `--as` labels too. All `--as` askers on one host together may have at most `decisions.max_open_external` (default 20) open: 6 `ask_cap_host`.
- **Ask limits (fixed).** `--question` ≤ 200 characters, `--rec` ≤ 600 (required, non-empty), `--context` ≤ 400, at most 6 `--option`s of ≤ 200 each. Over a limit exits 2 `field_too_long` naming the field; nothing is queued.
- **No forged answers.** Text matching `(?i)\[\s*answer\b` anywhere is refused with 6 `answer_forgery` on: `send` (text, file, stdin) and outbox entries, `start`/`lane` `--prompt` and `--prompt-file`, `restart --message`, `move --note`, every `ask` field, and framework tick actions (dropped and logged). Only core's relay writes `[answer <id>] Q: … — A: …`; answer text itself is not checked, because the operator wrote it.
- **Answers are verbatim.** `answer --text` is stored as given (trailing whitespace stripped) and delivered byte-exact. `--accept` stores the recommendation text exactly. `--choose N` stores `options[N-1]` exactly. Nothing paraphrases.
- **Host pushes preserve permission authority.** Internal `_host apply` rejects permission
  changes by managed callers with `operator_only`, including forwarded callers. Units may push
  other settings while retaining the current permission policy. Controller pushes preserve the
  operator's confirmed policy.
- **Audit.** Every operator-only command, successful or refused, commits `{ts, command, args, caller:{kind, unit?, client, tty?, ssh_client?}, host, result}` to the service audit table; permission changes add `from` and `to` (`config.md` §6.6).
- **`uninstall`** is operator-only without the flag: it is refused (6 `operator_only`) from any caller that resolves to a unit, and an external caller runs it as is. It has no `--operator` flag.
- **`agent_safe`** in the catalog is guidance: `false` means an agent should not call it unless the operator told it to. **Operator-only** is enforcement. Every operator-only command is also `agent_safe: false`.
- This guard stops well-meaning agents. It is not a sandbox: a Full Access agent runs as the user. OS/runtime isolation is a separate boundary (`config.md` §6, `docs/security.md`); see service.md §3 for same-UID key/state/tmux and ancestry limitations.

### 4.3 Unmanaged panes

`send`, `stop`, `restart`, `rename`, `close`, `set`, `refresh` and `dialog --choose` on an `other` row exit 6 `not_managed` with hint `airship adopt <pane>`. `attach`, `peek` and `dialog` (read) work on `other` rows. `move` on an `other` row adopts it in place and then moves it, as one operation.

### 4.4 Forwarded calls

- Origin service verifies and authorizes the actual requesting process before opening or multiplexing a delegated operation. Destination validates enrolled host identity, channel binding, sequence/replay scope and principal restrictions, then applies its own policy. The stricter restrictions win.
- TLS 1.3 inside SSH stdio authenticates services with pinned per-host anchors; `_service-bridge` only relays bytes. Neither bridge ancestry, environment JSON nor SSH account authentication grants operator authority. Original caller and parent survive delegation. See service.md §4.

---

## 5. Command tree

`[R]` read · `[W]` write · `[I]` interactive · `*` not agent_safe · `!` operator-only (implies `*`). Scope: local unless noted; `remote` runs on the target's host; `fanout` accepts `--host all`; `controller` runs on the invoking host and drives others.

```
Discover
  guide [--for auto|external|orchestrator|lane] [--format md|skill|agents-md]          [R]
  unit-commands <target> [--refresh]                                                    [R] remote
  commands [--all]                                                                     [R]
  help <command…>                                                                      [R]
  schema [<name>] [--raw]                                                              [R]
  whoami                                                                               [R]
  version                                                                              [R] remote
  doctor [--mesh] [--canary [--live]] [--repair] [--strict]                            [R] fanout  (--repair: [W]*)

Setup
  init [--framework default|none|PATH] [--permissions ask|auto|unattended] [--unattended]
       [--confirm PHRASE] [--scheduler | --no-scheduler] [--host-mode]                               [W]*
  uninstall [--keep-data] [--stop-units]                                               [W]!  fanout
  tour [--runtime stub|claude|codex] [--keep]                                          [W]  streaming
  host setup-prompt [TARGET] [--runtime claude|codex]                                     [R]
  host propose <id> --ssh ALIAS [--note TEXT] [--as LABEL]                               [W]
  host approve <id> --operator                                                         [W]!
  host add <id> --ssh ALIAS [host options] [--permissions MODE --confirm PHRASE] [--no-deploy]   [W]*
  host ls                                                                              [R]
  host show <id>                                                                       [R]
  host check [<id>|--all|--ssh ALIAS]                                                                [R]
  host deploy <id>|all                                                                 [W]*
  host set <id> [host options] [--permissions MODE | --unattended on|off]
                [--confirm PHRASE] [--apply next-restart|idle|now]                     [W]*  (permissions: !)
  host permissions                                                                     [R]
  host rm <id> [--force] [--uninstall]                                                 [W]*
  config get [KEY] [--resolved] [--raw] [--host ID]                                    [R]
  config set KEY VALUE [--host ID]                                                     [W]*
  config unset KEY [--host ID]                                                         [W]*
  config push [--host ID|all]                                                          [W]*
  config validate                                                                      [R]
  repo ls                                                                              [R]
  folders [--path PATH] [--cursor CURSOR] [--limit N]                                     [R] remote
  repo trust <dir> --operator                                                          [W]!
  repo untrust <dir>                                                                   [W]*
  skill install --claude|--codex|--print                                               [W]*
  server status                                                                        [R]
  server ensure                                                                        [W]
  server rehost app|launchd|systemd|cli [--app PATH]                                                [W]*
  mobile serve --https-origin URL [--port N] [--operator]                              [W]! streaming

Models and frameworks
  runtimes ls                                                                          [R] remote
  runtimes sign-in-status RUNTIME                                                       [R] remote
  runtimes sign-in RUNTIME [--attempt ID (--code CODE | --cancel)]                       [W]* remote
  models ls [--runtime claude|codex] [--all] [--refresh]                               [R] fanout
  models defaults                                                                      [R] remote
  models use claude|codex MODEL|default [--role default|orchestrator|lane|agent] [--tier T] [--effort E] [--provider ID] [--host ID]   [W]*
  models ctx claude|codex N|PCT|auto [--host ID]                                       [W]*   (auto = runtime-derived default)
  providers add <id> --name NAME --base-url URL [--wire-api chat|responses] [--header NAME=VALUE]... [--model MODEL]... [--stdin] [--host ID] [W]!
  providers ls                                                                        [R] remote
  providers rm <id> [--host ID]                                                       [W]! controller
  providers key <id> (--stdin | --remove)                                              [W]! remote
  providers test <id>                                                                 [R] remote
  providers models <id> [--refresh]                                                   [W] remote
  tiers ls                                                                             [R]
  role ls                                                                              [R]
  framework ls                                                                         [R]
  framework show [NAME] [--resolved] [--block B] [--render ROLE]                       [R]
  framework describe                                                                   [R]
  framework use NAME|PATH [--host ID|all]                                              [W]*
  framework new NAME [--extends NAME] [--block B]...                                   [W]*
  framework eject [NAME] [--to DIR] [--use]                                            [W]*
  framework diff [NAME]                                                                [R]
  framework validate [NAME|PATH] [--deep] [--strict]                                   [R] fanout
  framework settings [KEY [VALUE]]                                                     [R]/[W]*

Read
  usage [--host ID|all]                                                               [R] fanout
  status [--brief] [--watch [--interval S]]                                            [R] fanout  streaming(--watch)
  ls [--role R] [--parent UNIT] [--other] [--dead]                                     [R] fanout
  show <target>                                                                        [R] remote
  search <query> [target] [--limit N] [--before CURSOR]                            [R] fanout
  transcript <unit> [--session SESSION_ID] [--around EVENT_ID] [--tail N] [--before CURSOR] [--follow] [--full EVENT_ID]          [R] remote  streaming(--follow)
  peek <target> [--lines N] [--escapes]                                                [R] remote
  wait <target> --until idle|ready|exited|needs_you|answered [--timeout S]             [R] remote  streaming
  history ls [--limit N] [--name NAME]                                                 [R] fanout
  decisions ls [--status open|answered|delivery_unknown|resolved|all] [--asker A]                                [R] fanout
  decisions get <id> [--wait S]                                                        [R]  remote
  decisions resolve <id> --operator                                                   [W]! remote
  dialog <target>                                                                      [R] remote

Sessions
  start [name] [start options]                                                         [W] remote|auto
  adopt <pane> [--runtime-home PATH] [--as NAME] [--role agent|orchestrator] [--in-place|--reparent]
               [--wait S] [--force]                                                    [W] remote  streaming(--wait)
  release <target>                                                                     [W] remote
  send <target> (--text T | --file F | --stdin) [--queue] [--draft] [--attach PATH]... [--attach-range PATH:START:END]... [--attachment JSON]... [W] remote
  upload <file>… [--host ID]                                                           [W] controller
  attach <target> [--nest] [--shell]                                                             [I]* remote(ssh -t)  (--dry-run prints the argv)
  stop <target>                                                                        [W] remote
  restart <target> [--message T] [--fresh]                                             [W] remote
  interrupt <target>                                                                  [W] remote
  queue ls <target>                                                                    [R] remote
  queue cancel <target> <message_id> --revision N                                       [W] remote
  queue edit <target> <message_id> --revision N --text T                                 [W] remote
  queue reorder <target> <message_ids...> --revision N                                  [W] remote
  refresh <target> [--queue]                                                           [W] remote
  close <target>                                                                       [W] remote
  rename <target> <new>                                                                [W] remote
  auto <target> on|off                                                                 [W] remote
  set <target> [--provider ID] [--model M] [--effort E] [--ctx-limit N] [--apply next-restart|idle|now]   [W] remote
  history resume <id> [--as NAME] [--host ID]                                          [W] remote
  history forget <id>                                                                  [W]
  reap [--role R]                                                                      [W] fanout

Lanes
  lane <role> <ref> [lane options] [role flags]                                        [W] auto
  lane run <name> [placement options] [--cwd D | --worktree [--base REF]] -- ARGV…     [W] auto
  lane ls                                                                              [R] fanout  (= ls --role lane)
  lane stop <target>                                                                   [W] remote  (= stop)
  lane reap                                                                            [W] fanout  (= reap --role lane)

Decide
  ask --question Q --rec R [--option O]... [--context C] [--as LABEL]                  [W]
  answer <id> (--text T | --accept | --choose N) [--operator]                          [W]!  remote
  answer --accept-all [--ids ID,…] [--asker A] [--operator]                            [W]!
  dialog <target> --choose N --fingerprint F [--operator]                              [W]! remote

Move
  move <target> --to HOST|auto [move options]                                          [W] controller  streaming
  move check <target> --to HOST|auto|all [--workspace PATH] [--when idle|now] [--leave ID,…] [--fresh]    [R] controller
  move ls [--active|--attention|--recent]                                              [R] fanout
  move show <id>                                                                       [R]
  move wait <id> [--timeout S]                                                         [R] streaming
  move resume <id> [--take-over]                                                       [W] controller
  move cancel <id>                                                                     [W]
  move rollback <id> [--dest-down=HOST --operator]                                     [W]  (--dest-down: !)
  evacuate <host> [evacuate options]                                                   [W]* controller  streaming  (--when now: !)

Runner (inside lane panes)
  exec [exec options]                                                                  [W]*

Internal (hidden from help; listed by `commands --all`)
  hook <runtime> <event> [--statusline-command COMMAND]     no envelope (§8)
  tick [--fast] [--dry-run]
  _clear <unit> · _finish <unit> · _rehydrate <dir> · _host apply (host.json on stdin) · _upload (tar on stdin)
  _move check-source|check-dest|reserve|export|send|recv|prepare|fence|commit|release|finalize|abort|rollback|cancel|show|units|gc  <id> …
  _sign-in RUNTIME ATTEMPT
  _provider-exec <id> [--key STEP] -- ARGV…            no envelope (§8)
  _stub-tui [--emulate claude|codex]        no envelope (§8)
```

---

### Service, operation and offline maintenance commands

These additive catalog rows are native contracts; the frozen legacy reference need not implement them. All retain global JSON/quiet/verbose options; only writes accept dry-run. Service/maintenance are local-only; operation show/ls route to the selected host. `service run` is foreground and noninteractive; it never installs a manager.

| Command | Effect / authority | Output / exits |
|---|---|---|
| `service run` | write; verified external operator context, agent_safe false | foreground service; final envelope on stop with data `{stopped_by: "stop"\|"signal", generation, pending_operations}` (pending_operations = nonterminal durable operations left for the next start); 0,1,2,5,6 |
| `service status` | agent_safe offline read | `{running,ready,state,host,generation?,socket?,schema_version?,connection_error?}`; state stopped/connecting/ready/failed; 0,1,2 |
| `service ensure --operator` | verified external operator-only local write | `{running,ready,state,host,generation?,started,dry_run?}`; connect or start only the recorded owned service; 0,1,2,5,6,7 |
| `service stop --operator` | operator-only write | `{stopped:true,units_preserved:true}`; 0,1,2,5,6,7 |
| `operation show <operation_id> [--operator]` | principal-scoped agent_safe read; operator flag broadens only verified external lookup | `{operation:{id,command,phase,outcome,result?,created_at,updated_at}}`; 0,1,2,4,6,7 |
| `operation ls [--state unknown\|running\|all] [--unit NAME] [--operator]` | principal-scoped agent_safe read; default state unknown, unit filter only narrows | `{operations:[operation],state}`; 0,1,2,6,7 |
| `migrate check` | agent_safe offline read | `{eligible,blockers:[],plan}`; 0,1,2,6 |
| `migrate status` | agent_safe offline read | `{phase,engine,generation?,rollback_allowed}`; 0,1,2 |
| `migrate apply --operator` | operator-only offline write | `{phase,generation,rollback_allowed:false}`; 0,1,2,5,6 |
| `migrate abort --operator` | operator-only offline write, pre-acceptance only | `{phase,engine}`; 0,1,2,5,6 |

Internal `_service-bridge` is a scoped byte relay outside the envelope; it accepts no command/caller authority from JSON. Protected helper admission remains enforced even when invoked directly. Service run requires verified external authority; explicit operator flag is required only on rows that show it.

Every ordinary mutation gets one CLI-generated request key containing 128 random bits and Unix issue time, plus the Hello database generation. A new deliberate invocation is distinct; unknown mutations never auto-retry with a fresh key. The service emits Accepted{operation_id} before any external effect. CLI reports the ID on stderr text and every subsequent non-success envelope includes details.operation_id and details.inspect=`airship operation show <id>`. operation_outcome_unknown also retains request-key information. If the ID was lost, operation ls discovers the accepted work; neither inspection route resends input. Key reuse with different principal/payload refuses. Dry-run creates no operation intent, event, upload or reservation. Internal cursor replay stays private; existing full-host JSONL and final envelope rules are unchanged. See service.md §§5–7.

Unavailable ordinary reads return exit 7 `service_unavailable` without implicit installation/start. Connection failures include `details.stage`, `reason` and `retryable`; transient safe reads may retry twice with bounded backoff. Recovery hints name explicit `airship service ensure --operator` and offline `airship doctor --json`. Missing registration and disabled scheduler are distinct reasons; ensure does not initialize a new home or enable a disabled scheduler. A failed hello with a held owner lock leaves service status running but not ready. Maintenance refusal `migration_blocked` includes offline writer/delivery blockers. Unknown operation IDs use `operation_not_found` (not_found); out-of-scope lookup refuses without exposing stored payload. Lookup scope: same verified unit ID across launches; verified external with --operator sees any host operation; verified external without that flag sees external-principal operations on the host, never unit results. Callback helper scope does not include operation inspection. IDs/listings do not grant mutation/resume/cancel/input rights; see service.md §7. No changed exit meanings.

Request-key admission rejects an issue time older than 24 h or more than 5 min in the future
using idempotency_conflict/details.reason=key_expired. Generation mismatch uses the same code
with reason=generation. Service committed clock_floor prevents rollback from revalidating pruned
keys; doctor exposes wall-clock lag >5 min. Full terminal results live 7 days, tombstones 8 days;
unknown/unresolved operations never prune. Hard operation-row cap is 200,000 per generation,
10% reserved for lookup/cancel/recovery; new ordinary mutations return store_busy at 180,000.

Command text values larger than 512 KiB use hashed chunked bulk content; each public value has
an intentional 16 MiB UTF-8 byte ceiling. Refused content_too_large reports that ceiling before
acceptance/input; smaller semantic limits such as ask character counts remain. Dry-run validates
without persistent staging. Snapshot over 16 MiB emits one resync_required per attempt; after
3 consecutive oversized attempts CLI ends with not_ready/store_busy and remedy
`airship status --brief`, never a usable partial host frame or infinite retry. Service.md §§5–7
owns content hashing, generation/clock admission, retention and backpressure.

## 6. Command reference

Each entry gives flags, what it does, and `data` on success. Shared object shapes (`unit`, `other`, `decision`, `history`, `check`, …) are in §9.

**`doctor`** — `data`: `{verdict, checks:[check]}`. Failed checks exit 6
`requirement_missing`, retaining every check and listing failed ids in `error.details.failed`.
With `--host all`, prefix check ids and titles with the host and return the worst verdict
(`fail` > `wait` > `warn` > `ok`). An answered failing report is complete and does not cause
exit 8. Hosts without a report cause exit 8 `partial`; retain answered checks and original
errors in `error.details.hosts`. `error.details.unreachable` contains transport failures only.

`--mesh` separates reachability from peer health. A peer that answers `host check` passes
`mesh.<source>.<peer>` even when its verdict fails. Its failing checks (and warnings/waits)
follow as `mesh.<source>.<peer>.<check-id>` with the original detail and remedy. SSH alias
advice applies only to unreachable routes; other command failures retain their own remedy.
The worker's `host check` may make exactly one terminal read-only `doctor` transport call
to the peer, with no flags or stdin. That probe runs only the peer's local checks;
`--mesh`, `--repair`, canaries and routing flags remain blocked on forwarded calls.
Other blocked `transport.call` requests return usage `bad_args`, not unreachability.

`doctor` and registered-host `host check` report `runtime.<name>.login` freshly in the managed
tmux context, or explicitly the calling shell context when no managed server exists. On macOS,
Claude diagnostics compare native status in both contexts and explain differing credential
stores: GUI-service managed sessions use the login keychain, while SSH-shell sessions use file
credentials. A shell sign-in does not establish managed sign-in. A failed managed probe remains
unknown. To sign in for managed units, run `airship runtimes sign-in claude --host H`; the app's
Sign in action uses the same per-host managed-server flow. No credential contents are inspected,
copied or printed. `host check --ssh ALIAS` is a pre-install shell-context prerequisite probe;
use registered-host `host check H` after deployment to check the managed context. Its `install`
row fails on an older Airship install, so approval stops before changing the inventory.

### 6.1 Setup

**`init`** — create `$AIRSHIP_HOME`, publish built-in frameworks, register/start the tracked host service and independent tmux service, and write `config.json` if absent. Service owns tick scheduling; no periodic CLI tick entries are installed.
- `--framework` default `default`. `--permissions` default `ask`; a looser mode needs `--confirm "<mode> <host-id>"` (§6.2 rules). `--unattended` = `--permissions unattended`.
- `init` also installs the bundled `xterm-ghostty` terminfo in `~/.terminfo` using `tic -x` when available, recording owned files for uninstall. Missing or failing `tic` skips this optional step; existing user entries are preserved.
- `--no-scheduler` skips native service-manager registration/start (CI, containers); explicit foreground service run remains available. A bare rerun preserves that choice; `--scheduler` explicitly enables them again. The two flags exclude each other. `--host-mode` is used by `host deploy` and the installer on existing worker hosts: requires pushed settings, preserves framework and permission mode, creates no controller config. Plain worker `init` remains controller-only.
- `init`, `host add` and `host deploy` migrate a persisted controller id `local` to a saved machine-derived name; `host deploy all` sends the new controller identity and inventory to every worker. See `config.md` §2.
- Controller renaming waits for any moves to finish (exit 13 `move_in_progress`); running units stay live.
- `--dry-run` lists the planned service files in `files_outside_home` before anything is written. Test mode refuses native service registration and uses `--no-scheduler` for local and remote deploys (§1.5).
- Never prompts. Prints `no default models set: claude and codex will use their own defaults (airship models use …)` when none are configured.
- Until `init` has run, `doctor` reports fail `init.missing`. Without config the host identity is implicit `local`; service-dependent operations still require an explicitly running service.
- `data`: `{home, framework, permissions:{mode,label}, files_outside_home:[path], scheduler:{backend, installed}, server:{hosted_by, service}}`. The existing scheduler field describes the host-service manager backend/installed state for compatibility; it does not imply periodic CLI jobs. Every file written outside `$AIRSHIP_HOME` is listed; uninstall reverses exactly these.

**`uninstall`** — operator-only: refused with 6 `operator_only` when the caller resolves to a unit (from inside a managed or adopted pane, §4.1); a plain shell runs it directly, with no `--operator` flag. Reverse every authoritative install record (host/tmux services, legacy entries if present, folder trust, skills, symlink, unchanged owned worktrees/refs), stop only the verified owned tmux server, then remove AIRSHIP_HOME. Compatibility install.json is import/export, never a second writer. Full steps: `config.md` §8.2.
- Live units: exit 6 `units_running` with `details.units`, unless `--stop-units` (each is stopped and archived; session ids kept). A non-terminal move: exit 13 `move_in_progress` (never overridden). `--keep-data` keeps config, decisions, history, worktrees and audit. `--host all` uninstalls workers first, then the controller. `--dry-run` returns the plan.
- `data`: `{hosts:{<id>:{removed:[path], kept:[{path, reason, moved_to?}], stopped_units:[name]}}, unreachable:[host]}`. Exit 8 if a host was unreachable.

**`tour`** — throwaway walkthrough and live smoke test: the verified external operator starts an isolated unit through public admission, streams send/wait/peek/list/stop steps and verifies the byte-exact native user event in the original session before cleanup. `--runtime` defaults to `stub`, whose adapter runs the native fake TUI with a private runtime root. `--keep` retains a successful tour unit. Failure and signals still attempt ownership-checked cleanup; uncertain operations preserve their inspection details and are never resent. Uses a separate unit-name prefix `tour-` and never touches other units.
- `data`: `{steps:[{name, ok, ms, detail}], kept:[target]}`.

**`host setup-prompt [TARGET] [--runtime claude|codex]`** — agent-safe, read-only brief.
Returns `{runtime, target_hint, prompt}`; text output is the copyable prompt. The optional
hint is quoted as untrusted data. No SSH, runtime or service starts. The brief identifies
the controller and target, explains user-only setup actions, SSH keys/aliases, OS prerequisites,
runtime installation/login, pre-registration checks, proposal and answer polling.

**`host propose <id> --ssh ALIAS [--note TEXT] [--as LABEL]`** — controller-only,
agent-safe request. Uses the same read-only connection checks as `host check --ssh` and
records `{decision, check, hint}`. Standard ask caps, caller identity, field limits and
answer-forgery guards apply. Inbox-capable units receive pane delivery; outside agents
supply `--as` and poll `decisions get`. Lanes cannot propose. The decision's optional
`action` is `{kind:"host.add", host_id, ssh, check}`. No inventory, deployment, permission,
SSH configuration or service changes occur. Failed prerequisite rows remain reviewable.

**`host approve <id> --operator`** — operator-only controller action for an open machine
proposal. Rechecks SSH and prerequisites, refuses failed prerequisites, runs `host add`
with Asks first and deploy, then `host check`. Returns `{decision, delivery, reason,
host_id, check}` and delivers the resulting health report as the decision answer.
Failures remain inline, retain `action.error`, and leave the proposal open for explicit
operator retry; an interrupted deployment resumes only its own matching inventory entry.
Already answered or moving proposals never deploy. Generic `answer --accept` and
`--accept-all` cannot execute typed actions; use this approval command. A free answer
such as Not now declines without adding a machine. Dry-run performs no deployment or answer.

**`host add <id> --ssh ALIAS`** — add a host to the inventory and (unless `--no-deploy`) deploy to it.
- Host options (also on `host set`): `--label L`, `--slots N`, `--heavy-slots N`, `--min-free-pct N`, `--min-disk-gb N`, `--tags a,b`, `--accepts orchestrator,lane,agent`, `--evacuate-target on|off`, `--extra-path DIR,…`. Meaning and defaults: `config.md`.
- `data`: `{host:<host config>, deployed:bool, check:{verdict, checks:[check]}}`.

**`host ls`** — `data`: `{hosts:[{id, label, ssh, local:bool, slots, heavy_slots, accepts, tags, permissions:{mode,label}, evacuate_target}]}`. No ssh; reads config only.

**`host show <id>`** — `data`: `{host:<config>, permissions:<host permissions §9.8>, affected_units:[target], audit_tail:[audit entry], version, reachable}`.

**`host check <id>|--all`** — reachability, native platform/service compatibility, tmux ≥ 3.2, runtimes installed/logged in and version skew. `data`: `{hosts:{<id>:{verdict, checks:[check]}}}`. With `--ssh ALIAS` (exclusive with id/`--all`), checks an unregistered target without installing Airship: strict host-key verification, BatchMode SSH, supported native platform, tmux, runtime versions and sign-in, Homebrew or Linux user services/lingering. Authentication output is classified on the target and never returned. Exit 0 even with failed checks (read). A named host without a report retains its original command error (for example exit 6 `version_skew`); exit 7 denotes a transport failure only. With `--all`, missing reports become fail checks with the original error retained in the host's optional `error` field.

**`host deploy <id>|all`** — select the matching checksummed native platform artifact, copy over existing SSH routing, enroll the service host anchor through the authorized deployment route, push host settings/framework chain and run `init --host-mode`. Preserve `{hosts:{<id>:{ok,version,python,framework_digest}}}` with `python:null` in native responses; it is not a dependency probe. Exit 8 if some hosts failed. Native bytes never use the legacy artifact extension.
- Source invocations use the authorized native build artifact; installed invocations use the matching native artifact. Redeploy preserves `init --no-scheduler`; explicit `init --scheduler` enables registration. No live upgrade/migration without the offline preconditions in service.md §8.



Running units retain their processes and conversations, including adopted/reparented units. Pushed permission
changes remain pending until the next restart; deploy never schedules an idle policy restart. Explicit
`host set --permissions … --apply idle` may resume the same conversation at a ready point. If its launch
spec, session id or transcript is unavailable, tick reports `restart needed` and leaves the unit running.

Deploy and installer upgrades preserve live unit processes, launchers, per-session
hook/statusline settings and existing plugin directories. Service changes that
would unload jobs wait while the managed tmux server is running. Status exposes
`tmux.server.services_pending`; retry `airship init` on that host after the server
stops naturally. Deploy never restarts units to apply new launch settings;
those take effect on their next start or restart.

**`host rm <id>`** — remove from inventory. Refused with 6 `host_has_units` if the host has live units, unless `--force` (which only forgets; it never stops remote units). `--uninstall` runs `uninstall` on that host first. `data`: `{removed:<id>}`.

**`config get [KEY]`** — `data`: `{key, value, source}` or, with no key, `{config:{…}}`. `--resolved` adds defaults and per-host overlays applied for `--host ID`. `--raw` prints the file as is (works even when it doesn't validate).

**`config push [--host ID|all]`** — push `host.json` to hosts; this is how a hand edit to `config.json` takes effect (`config.md` §5.2). `data`: `{pushed:[host], stale:[host]}`; exit 8 `stale_hosts` if any was unreachable.

**`config validate`** — `data`: `{valid, errors:[{path, line, key, message}]}`. Exit 0 either way (it is a read).

Config-changing commands run only on the controller; on a worker they exit 6 `not_controller` with the controller named in the hint. A `config.json` that doesn't parse or validate makes every command except `config get --raw`, `config validate` and `doctor` exit 2 `config_invalid`.

**`config set KEY VALUE` / `config unset KEY`** — VALUE is parsed as JSON when it parses, else taken as a string. Keys and types are checked against `airship schema config` (unknown key → 2 `unknown_key`; wrong type → 2 `invalid_value`). `--host ID` writes the `hosts.<id>` overlay. Model values are checked against the target host's roster: a miss is a warning, never a failure. Then `host.json` is pushed to affected reachable hosts.
- `hosts.*.permissions*` keys are always refused for every caller, 6 `protected_key`, hint `airship host set <id> --permissions …`.
- Changing a default never touches running units (use `set`).
- `data`: `{key, value, previous, pushed:[host], stale:[host]}`. Exit 8 `stale_hosts` when any target host was unreachable.

**`repo ls|trust|untrust`** — repo executables (`.airship/gate`, `.airship/rehydrate`, `command` blockers in `.airship/move.json`) only run in trusted repos (`frameworks.md` §3.4). `trust` records the realpath on this host and is operator-only. `data`: `{repos:[{path, identity, trusted, trusted_at}]}`.

**`folders [--path PATH] [--cursor CURSOR] [--limit N]`** — read-only directory discovery on
the selected host, before any unit exists. Requires a verified external caller, including
authenticated external delegation; no `--operator` flag. Managed units, helpers and unverified
callers cannot browse arbitrary account folders. It never starts a runtime, creates a folder,
reads file contents, clones repositories or changes repository trust.

`--path` omitted, empty or `~` selects the destination service account's home. `~/project` and
relative paths resolve there; absolute paths address that host unchanged. The origin never
expands the destination home. Existing folders outside the home remain supported. Requested
paths are canonicalized, including symlinks; the result exposes the actual selected directory.
Entries contain immediate directories only, including marked directory symlinks. Listing checks
symlink target metadata only to classify directories; it never inspects their contents or repository
markers. Selecting one explicitly browses its canonical destination.
Broken symlinks, regular files and non-UTF-8 names are omitted. OS account access controls apply;
home is a starting location, not a filesystem confinement boundary. No shell or Git process runs.

Data is `{host,home,path,parent,entries:[{name,path,repository,symlink}],next_cursor}`. `parent` is
null at the filesystem root. A `.git` entry indicates a repository without reading its content
or associating it with a repository on another host. Names sort by UTF-8 byte order. `--limit`
defaults to 100 and accepts 1–200; encoded entries consume at most 256 KiB. Each request scans
at most 20,000 immediate entries with a two-second budget checked between entries, retaining at most one page plus one
entry. Paths are at most 4096 bytes. Opaque continuation cursors bind the host, canonical directory,
filesystem identity, modification timestamp and last returned name. Directory changes or a
different requested path invalidate continuation: refresh starts a new first page. This is a
bounded live listing, not a durable filesystem snapshot. Missing, unreadable, oversized or
changed folders return `invalid_value` with Refresh, Home or explicit-path recovery guidance.

**`skill install`** — write the generated airship skill for Claude (`--claude`) or Codex (`--codex`; location settled by spike 7, `testing.md` §9), or print it (`--print`). Records written paths in `install.json` for `uninstall`. `data`: `{target, files:[path]}`.

**`server status|ensure|rehost`** — the managed tmux server (`tmux-and-decisions.md`). `status` data is the host `tmux` object (§9.2). `ensure` starts it if needed (called implicitly before every `new-session`). `rehost MODE` rewrites the service definition without reloading a running server; `data.rehost_pending` is true until the server next starts. `data.files_outside_home` lists the recorded external service files for the setup summary.

`rehost app --app PATH` chooses an explicit Airship.app bundle; without `--app`, it
searches Applications. Mounted disk images and App Translocation copies are refused:
copy the app to Applications first. App hosting uses `<bundle id>.tmux`, normally
`party.airship.app.tmux`; CLI launchd hosting uses `party.airship.tmux`. Reinstall
retires legacy labels before installing replacements only when the managed server
is stopped; otherwise `services_pending` records the deferred migration.

**`mobile serve`** — explicitly start the optional mobile companion bridge in the foreground.
Requires `--operator`; managed callers and forwarded starts are refused. `--https-origin URL`
is the trusted reverse proxy's HTTPS origin, without a path or credentials. `--port N` defaults
to 8765; the bind address is always `127.0.0.1`. `--host` is rejected. `--dry-run` returns the
plan without creating a credential or opening a socket.
- A missing `mobile.token` under `$AIRSHIP_HOME` is generated with 256 bits of entropy and mode
  0600. Existing unsafe or invalid files exit 6 `mobile_token_invalid`. No token is printed.
- A startup event contains only the loopback address, HTTPS origin and token file path. Ctrl-C
  or SIGTERM stops the bridge, with exit 130; no service is installed or restarted.
- Only status (including its optional NDJSON stream), decisions, peek, queued send and single text answer routes are exposed. CLI
  policies remain authoritative. HTTP responses use `airship/v1` envelopes. Authentication
  failures use `mobile_unauthorized`; forbidden browser/Host requests use `mobile_request_refused`.
  A lost, timed-out, oversized or malformed CLI result uses exit kind `unreachable`, code
  `mobile_outcome_unknown`, with `details:{outcome:"unknown",retry:false}`. A write may already
  have happened: clients must inspect state and never retry or replay it automatically.
- `data` (dry-run): `{bind, port, https_origin, token_file, foreground:true}`. Setup, route
  schemas, limits and proxy requirements: `docs/mobile.md`, `airship schema mobile`.

### 6.2 Permission modes

Modes: `ask` (default; "Asks first"), `auto` ("Auto-review"), `unattended` ("Full Access"). What each means, how it is shown and audited: `config.md` §6. Exact flags per runtime: `runtimes.md` §3.1.

**`host set <id> --permissions MODE`** (alias `--unattended on|off` = `unattended|ask`):
- Loosening (`ask → auto`, `* → unattended`) needs `--confirm "<mode> <host-id>"`, e.g. `--confirm "unattended box-a"`. The phrase names the host so a phrase copied for one host can't flip another. Tightening never needs it.
- Without the phrase: nothing changes, exit **2** `confirmation_required`. stderr shows what changes, which running units are affected, how to undo, and the exact command to confirm. The envelope carries the same text:

```json
{"schema":"airship/v1","ok":false,"command":"host set","host":"studio",
 "error":{"kind":"usage","code":"confirmation_required","message":"switching box-a to Full Access needs confirmation",
  "hint":"add --confirm \"unattended box-a\"",
  "details":{"from":"ask","to":"unattended","phrase":"unattended box-a","affected_units":["box-a:builder-1","box-a:planner"],
             "explanation":"New Claude/Codex sessions on box-a run every command without asking and without a sandbox.",
             "undo":"airship host set box-a --permissions ask"}},"data":null,"warnings":[]}
```

- Managed callers are refused with 6 `operator_only` before the phrase is checked.
- `--dry-run` needs no phrase: it returns the plan in `data` (`affected_units`, `will_restart`, `unchanged`, `skipped`, `apply`) and changes nothing. The app uses it to fill the Permissions sheet.
- `--apply`: `next-restart` (running units keep their mode until they restart, resume or move), `idle` (restart each affected unit at its next ready point on the same session id), `now` (interrupt, then restart). Default: `idle` when tightening, `next-restart` when loosening. Units adopted in place are never restarted; they appear in `skipped`.
- `data`: `{host, from, to, apply, will_restart:[target], unchanged:[target], skipped:[{unit, reason}], undo, policy_stale:false}`. If the host is unreachable the change is stored, `policy_stale` is true, and the exit is 8.

**`host permissions`** — `data`: `{hosts:[{id, mode, label, changed_at, changed_by, previous, policy_stale, degraded:{runtime:reason}, looser_units:[target]}]}`.

`host show <id>` adds `permissions.flags`: `{<runtime>:{<mode>:[argv…]}}`, the exact flags each mode passes on that host (from the adapters), for the app's "Details" disclosure.

Text-mode `status` and `ls` print one banner line per Full Access host before anything else.

### 6.3 Models and context

Resolution order and validation live in `config.md` and `runtimes.md`. The CLI pieces:

**`runtimes ls`** — `data`: `{runtimes:[{name, installed, version, min_version, logged_in, remedy, caps:{hooks, session_id_at_launch, refresh_mode, exec_mode}, permission_modes:[mode]}]}`. `stub` appears only with `AIRSHIP_TEST=1`.

**`runtimes sign-in-status RUNTIME [--host ID]`** — fresh native sign-in state and any
current attempt, with the `sign-in` schema. Read-only; never starts login. Only one
host is accepted. `logged_in: null` means unknown or an active attempt, not signed out.

**`runtimes sign-in RUNTIME [--host ID]`** — starts the runtime's official login in a
bounded detached helper on that host and returns immediately. Repeating while active
returns the same attempt; already signed in returns `signed_in`. No prompt, terminal,
browser launch, or credential transfer is performed by Airship's CLI. Open the returned
URL in a browser, enter `device_code` there if present, and poll sign-in-status.
Claude's browser return code goes to `runtimes sign-in RUNTIME --attempt ID --code CODE`;
`--attempt ID --cancel` cancels that attempt. The attempt id prevents stale submissions.
The code is passed directly to the native process through a private pipe, without saving
or logging it. `--dry-run` never starts, submits or cancels a login. `stub` is test-only.

Data: `{runtime, installed, logged_in, state, attempt, expires_at, url, device_code,
manual_code, input_required}`. States: `signed_out`, `unknown`, `not_installed`, `starting`,
`waiting`, `cancelling`, `signed_in`, `failed`, `expired`, `cancelled`. Attempts last at most
10 minutes. Terminal states clear URLs and codes. Process success must also pass native
login status before reporting `signed_in`. Failure/expiry are readable state, with retry
or native terminal login available. No logout, account switching or credential management
is provided. Exit 4 `runtime_not_installed`, 5 `sign_in_changed` for stale/unready attempts,
6 `sign_in_unsupported` for a CLI lacking the native flow, 7 for an unreachable host.
Internal `_sign-in RUNTIME ATTEMPT` claims and drives exactly one recorded attempt.

**`models ls`** — roster per runtime per host. See §9.6. `--all` includes hidden entries; `--refresh` bypasses the 10-min roster cache.

**`models defaults`** — effective model, effort and ctx limit per runtime × role on one host, with the source of each value. See §9.6.

**`models use RUNTIME MODEL|default`** — sugar for `config set`:
- `--role R` (default `default`) writes `models.<rt>.<role>.model`; `default` as the value writes `null` (inherit the next non-null value in config.md §7.2; the runtime chooses when the chain is empty).
- `--tier T` writes `tiers.<T>.<rt>.model` instead.
- `--effort E` also writes the matching `.effort`. An effort the model doesn't list exits 2 `invalid_effort` with the valid values (skipped when the model isn't in the roster).
- `--host ID` writes the host overlay.
- `data`: as `config set`, plus `{effective:<models defaults row>}`.

**`models ctx RUNTIME N|PCT|auto`** — writes `context.<rt>.limit` (`350k`, `350000`) or `context.<rt>.limit_pct` (`70%`, `0.7`); `auto` clears both, falling back to the built-in default (Claude 70 % of the window; Codex's own compaction point). Out-of-range values exit 2 `invalid_ctx_limit` with the valid range.

**`set <target>`** — change one running unit:
- `--model M`, `--effort E`, `--ctx-limit N|PCT`, `--apply next-restart|idle|now` (default `idle`).
- `--ctx-limit` applies immediately for runtimes whose refresh reads unit state (Claude); for Codex it needs a restart (the window is a launch flag) and follows `--apply`.
- `--model`/`--effort` always restart on the same session id, per `--apply`.
- `data`: `{unit, applied_now:{field:value}, pending:{field:value, apply}, message}`. Adopted-in-place units: model/effort changes refused 6 `not_managed` with hint "reparent to apply".

**`tiers ls`** — `data`: `{default, order:[name], tiers:[{name, use, effort:{claude, codex}, model:{claude, codex}, source}]}`. `model` is the user's resolved model for that tier now, or `null` (inherit the next non-null value in config.md §7.2). Under framework `none`: `{tiers:[]}` plus a warning.

### 6.4 Frameworks

Full contract: `frameworks.md`.

- **`role ls`** — `data`: `{roles:[{name, kind, summary, ref:{type, pattern, help}, flags:[…], default_tier, weight, runtime, requires_unattended}]}`.
- **`framework ls`** — `data`: `{active, frameworks:[{name, version, source:"builtin|user|path", path, digest, active, hosts:{<id>:digest}}]}`.
- **`framework show [NAME] --render ROLE [--host H]`** — read-only launch brief preview; forwards to the selected host. `data`: `{identity, role, host, brief, inputs:{name,cwd,runtime,ref,vars,resolver}}`. Uses sample name `preview`, current directory, empty task/ref, default runtime and no parent; skips resolver hooks and writes no state. Incompatible with `--resolved` or `--block`.
- **`framework show [NAME]`** — `data`: `{identity, readme, resolved:<framework.json with "$from" provenance>}` (`--resolved`), or one block with `--block`.
- **`framework describe`** — the app's and guide's feed. See §9.7.
- **`framework use NAME|PATH`** — writes config and syncs the chain to `--host` (default all reachable). `data`: `{framework, identity, keep_launch_framework:[target], synced:[host], stale:[host]}`.
- **`framework new NAME [--extends default] [--block roles.build]…`** — scaffold a child in `$AIRSHIP_HOME/frameworks/NAME/` copying only the named blocks and the files they reference. `data`: `{path, files:[path]}`.
- **`framework eject`** — flatten the chain into one standalone directory. `data`: `{path, ejected_from, validate:{verdict, checks}}`.
- **`framework diff`** — `data`: `{against, changes:[{path, kind:"added|removed|changed"}]}`.
- **`framework validate`** — `data`: `{identity, verdict, checks:[check]}`. Exit 14 `framework_checks_failed` if any check fails (with the checks also in `error.details.checks`); 0 otherwise. With `--host all`, retain per-host reports in `data.hosts`, prefix aggregate check ids and titles with the host, and use the worst check verdict. Answered failing reports still exit 14; exit 8 applies only when a host could not be validated, with original errors in `error.details.hosts`.
- **`framework settings [KEY [VALUE]]`** — get or set `framework_settings.KEY`. Same rules and output as `config get/set`.

### 6.5 Read

**`usage`** — local plan snapshots and retained-session token spend. See §10. Accepts only global flags.

**`status`** — the full view of every host. See §9.2. `--brief` returns only `capacity` and `metrics` per host (no screen captures; used by placement). `--watch` streams per-host `host`, `host_beat` and `host_error` events (§2.4) every `--interval` seconds (default 5, minimum 2) until killed. Writing `refresh` on stdin forces full frames from every host; EOF is ignored. Exit 8 when any host could not be checked; `data` still holds every host and any returned partial status, with original errors in `error.details.hosts`. Only transport failures set `reachable:false`; an answered command error has `reachable:true` and a non-null `error`. Error rows never replace the successful status cache. Watch errors retain their original kind so clients can distinguish these cases.

**`ls`** — flat unit list across hosts. See §9.3.

**`show <target>`** — one unit in full. See §9.4. Optional `exit` is the observed pane exit code (null when unknown); `finished` is the first recorded exit observation in epoch seconds, or null. Command argv remains in `spec.argv`; `peek --lines 200` reads the retained live output tail.

**`peek <target>`** — `data`: `{unit, host, target, activity, lines:[string], captured_at}`. `--lines` default 40, max 2000. `--escapes` keeps SGR sequences. Works on `other` rows.

**`transcript <unit>`** — structured conversation, read-only, agent-safe, remote scope.

## Command

```
airship transcript <unit> [--host H] [--tail N] [--before CURSOR] [--follow] [--full EVENT_ID] --json
```

- Reads the unit's runtime session file (Claude `projects/<key>/<session>.jsonl`, Codex `rollout-*.jsonl`;
  the runtime adapters already locate both) and normalizes it. Read-only. `agent_safe`, scope `remote`
  (forwarded to the unit's host like `peek`), `AIRSHIP_CLIENT` honoured.
- Default: the last `--tail` events (default 200). `--before CURSOR` pages earlier history.
- `--follow`: emit the tail, then stream new events as the file grows, until stdin closes, the pipe
  breaks or the immutable unit becomes unavailable. A follower stays alive while the session or
  transcript is unavailable, and emits `transcript_reset` followed by native events when authenticated
  session binding or source identity changes. It continues within that same unit. Missing source data does
  not imply input is unready or accepted. Never busy-poll: block on file growth (kqueue/inotify where available, else a sleep of
  at least 250 ms between stat checks), and exit cleanly on EOF of stdin or a broken pipe without a traceback.
- `--full EVENT_ID`: one event with untruncated `text` / `result.text` / `result.diff`.
- In-place adoptees use their recorded session and working directory through the runtime adapter.
  Missing transcripts return empty events with optional `reason`: `session_unknown`,
  `transcript_missing`, or `runtime_unsupported` (protocol.md §8.1). Known session IDs are
  retained. Unsupported-runtime `--follow` returns immediately. Missing units use the existing not-found exit.

## Output

Non-follow envelope `data`:

```json
{"unit": "orchestrator", "host": "local", "runtime": "claude", "session_id": "…",
 "events": [ … ], "before": "<cursor for older page or null>", "cursor": "<resume cursor>"}
```

`--follow` writes one line per event, in the same envelope style as `status --watch` events:

```json
{"schema": "airship/v1", "event": {"type": "transcript", "unit": "orchestrator", "host": "local", "data": { …event… }}}
```

plus `{"type": "transcript_reset", "data": {"session_id": "…"}}` when the unit starts a new session
(restart, `/clear`, compaction into a new file), after which the client discards its list.

## Event

```json
{
  "id": "stable within the session; the same id for the same item across reads",
  "ts": 1793201755.2,
  "kind": "user | assistant | thinking | tool | notice",
  "text": "markdown (user, assistant, thinking, notice)",
  "truncated": false,
  "model": "optional, assistant only",
  "tool": {
    "call_id": "…",
    "name": "Bash",
    "category": "shell | edit | read | search | web | task | plan | other",
    "title": "one line: the command, the file path, the query",
    "input": {"…": "compact, truncated"},
    "status": "running | ok | error",
    "result": {"text": "truncated output or null", "diff": "unified diff for edits or null", "exit": 0}
  }
}
```

- One `tool` event per call. When its result arrives, the CLI re-emits the event with the same `id`
  and the result filled in; clients replace by `id`.
- `notice`: compaction, interruptions, runtime errors, session start. Short text.
- Each `text` and `result.text` is capped at 16 KB and each diff at 64 KB, with `"truncated": true`.
- Unknown record types in the runtime files are skipped, never fatal.

## Interaction (existing commands, unchanged)

- Send a message: `airship send <unit> --text TEXT --json` (through the ready gate).
- A blocking runtime dialog (permission prompts): the status feed's `blocked` field says so; read it with
  `airship dialog <unit> --json` and answer with the existing choose path.
- Interrupt a turn: `airship interrupt <unit> --json`; the session and transcript remain open.

### Paging and stream details

`--full` returns the usual data object with exactly one item in `events`. It cannot
be combined with `--follow` or `--before`. Unknown event ids, invalid or stale cursors,
and nonpositive tails exit 2 `invalid_value` (incompatible flags: `bad_args`). No new
error codes are introduced. Pages are chronological; tools occupy their call position
and contain the latest available result. `before` is null at the oldest page. Cursors
are opaque, session-scoped tokens; `cursor` identifies the newest event read.
`--full` lifts text and diff caps; tool inputs remain compact. Caps count UTF-8 bytes.
Missing timestamps normalize to 0.0. Missing output, diff and exit status are null.

Follow emits the selected tail and then new or updated events. Each line also carries
the standard outer `command` and `host` and an event timestamp, as other CLI streams do.
It ends with the normal success envelope on stdin EOF or session change; consumers
identify event lines by the absence of `ok`. A broken output pipe exits 0 quietly.
File truncation or replacement resets the list and replays the replacement file;
a new unit session emits `transcript_reset` and ends the subscription. Reconnect to
read that session. Adapters discover native session changes independently of the status feed: Claude
reads the PID session record; Codex rechecks exact rollout ownership after session
directory changes and caches it while idle. File notifications use kqueue on macOS or inotify on Linux, with
a 500 ms wait for state changes and on platforms without file notifications.

Claude tool results update the call event; edit diffs use the old/new fragments in
Edit, MultiEdit and Write inputs. Codex response items are canonical; mirrored
`event_msg` messages/reasoning are skipped to avoid duplicates. Native apply_patch
hunks become unified diffs of the supplied fragments (line numbers start at 1 when
the runtime provides no source line numbers). Deleted files whose contents are
absent carry file headers only. Encrypted reasoning without a visible summary is
skipped. Compressed Codex `.jsonl.zst` histories use the optional `zstd` executable;
if unavailable or decoding fails, a notice explains that history is unavailable.
No runtime is launched, no native configuration is modified, and the status feed
is unchanged. Turn interruption is cataloged as `interrupt`; lifecycle Stop remains a separate action. Schema: `airship schema transcript`.

**`search <query> [target]`** — retained conversation search, read-only, agent-safe.

```
airship search 'retry boundary' [host:unit] [--host ID|all] [--limit N] [--before CURSOR] --json
airship transcript unit --host ID --session SESSION_ID --around EVENT_ID --tail 40 --json
airship transcript unit --host ID --session SESSION_ID --full EVENT_ID --json
```

The default scope is all recorded units on the current host. An optional unit narrows it; an explicit
`host:unit` or `--host ID` selects a host, and `--host all` searches inventory hosts concurrently (eight
at a time, eight-second transport deadline). Unqualified names are local; search never guesses a remote
unit or infers ownership from a working directory. Live state, closed history and durable session
references establish ownership. Session changes recorded after installation retain both old and new IDs,
including `/clear` and refresh; preexisting closed history supplies older IDs. Unknown earlier ownership
cannot be reconstructed safely. Codex lookup includes `archived_sessions`.

A native file created while the service was offline may remain unbound after its process exits.
Its path, ID, timestamp and working directory do not establish retained unit ownership.
`transcript --session` refuses such an unrecorded binding with `invalid_value`; current transcript
keeps `session_unknown`. Restart preserves the file and refuses a fresh replacement when it may
belong to that launch. This refusal does not claim public transcript recovery or native receipt.

Only literal Unicode case-folded substring matching is supported. There are no regexes, globbing, word
operators, stemming or fuzzy matching. Whitespace is significant. A query must contain non-whitespace
and have at most 256 Unicode scalars. Put `--` before a query beginning with a dash. Search covers
normalized message/thinking/notice text, tool titles, serialized input, output and diffs; it excludes
native metadata and subagent transcripts. `--limit` defaults to 30 and accepts 1–100.

Each result has `{host, unit, runtime, session_id, event_id, ts, snippet, ranges}`. `ranges` are up to
32 half-open Unicode-scalar offsets in the original snippet, including case folds that expand a scalar.
Snippets have up to 336 scalars (80 before a 256-scalar match); timestamps are event timestamps with a
0 fallback. Ordering is `(ts, host, unit, session_id, event_id)` descending; missing timestamps sort last.
The top-level data object is `{results, complete, before, cursor, warnings}` (schema `search`).

Snippet maps are built over bounded overlapping chunks, and query/context payloads are prepared one at a time; a result page can stop early at its deadline and provide a continuation.

The host service maintains a private derived SQLite transcript index through its bounded storage context; it is not a second authoritative state writer. Each index pass targets 8 MiB of complete JSONL records and two seconds; one record, capped at 4 MiB, may cross the remaining byte budget. Parsing stays in runtime
adapters. A partial index pass returns `complete:false`, empty results and a non-null `before`;
continue with the same query and cursor. Results are withheld until the index is complete so unseen
sessions cannot upset newest-first ordering. Substring queries and indexed context reads have their own
two-second SQLite progress deadline; lock waits are 250 ms. Timeouts use exit 5 `timeout`, with a narrow
scope/retry hint. Native transcript fallback discovery is bounded to 250 ms / 50,000 directory entries per lookup; missing or undiscovered files produce a coverage warning. Metadata discovery is capped at 10,000 retained references. Oversized/malformed
records, missing files and compressed `.zst` histories are explicitly reported in `warnings`; decompress
compressed histories to search them. No runtime is launched. This search index is a disposable local
copy of normalized conversation text, mode 0600; removing it invalidates cursors and rebuilds on search.

Once complete, a cursor pins immutable indexed event versions and a keyset boundary. Appends, tool
updates and transcript replacement do not duplicate or reorder the remaining snapshot results. New
queries see updates; changing query scope invalidates the cursor (exit 2 `invalid_value`). Multi-host
cursors retain one snapshot/boundary per host and merge newest-first. Host failures use exit 8 `partial`
with successful results in `data` and failures in `error.details.hosts`. Warnings cap at 20 entries.

A result anchor is the tuple `(host, unit, session_id, event_id)`. Explicit `transcript --session` reads
that retained session from the index, even if the unit has closed or now runs a different session.
`--around EVENT_ID` returns up to 101 bounded chronological events centered on the hit (`--tail` caps
at 100 for context). `--full EVENT_ID` returns one indexed event with text/diff caps lifted. Tool input
caps remain. `--before` pages the same indexed session. These reads never follow a historical session.
`--session` conflicts with `--follow`; `--around` conflicts with `--full`, `--follow` and `--before`
(exit 2 `bad_args`). Unknown session/event/cursor uses `invalid_value`. `--around` without `--session`
selects context in the current transcript. Existing tail/full/follow behavior stays compatible.

**`wait <target> --until COND`** — block until the condition holds. Conditions: `idle` (activity idle), `ready` (idle, no dialog, no draft — the send gate), `exited` (pane dead or unit stopped/done/failed), `needs_you`, `answered` (all decisions the unit asked are answered). `--timeout` default 600. Emits `waiting` events. `data`: `{unit, until, met:true, activity, waited_s}`. On timeout: exit 5 `timeout` with `data.met:false` and the current activity.

For a fresh verified-owned runtime, `ready` may precede creation of the native transcript and session ID.
The adapter must verify its first-input composer under the current launch/process fence;
`session_id` may be preallocated or null and `observation_complete` stays false until the native transcript exists.
Trust/login/dialog blocks still prevent readiness. The first queued send is confirmed only by
the real session's exact native receipt, with no automatic retry of uncertain input.

Public unit rows and current transcript pages expose immutable `unit_id`, current `launch_id`
and `conversation_revision`. Unit rows retain display `id`. Clients may use `unit_id` as a target
and `send --launch-id ID --conversation-revision N` to require that captured binding atomically
when accepting input. Either stale fence returns `busy` before queue mutation or native input.
Initial native binding retains revision zero; authenticated same-launch conversation replacement
increments it. Queue messages retain the revision under which they were accepted; old pending and
unknown messages never move to a replacement conversation. Missing legacy ownership after retained
clear evidence remains visibly unassigned and cannot drain automatically.
Ordinary non-draft delivered queue rows include `native_event_id` identifying the exact public transcript user event
in `session_id`; older retained rows and draft-paste receipts may omit it. An authenticated clear control instead carries
`control_receipt:{kind:"clear",session_id,conversation_revision}` naming the next native conversation, while retaining
its original queue ownership and omitting `native_event_id`. Text and client time are not receipt identity.
Close archives pending and uncertain input without changing its text, attachments, IDs, ownership or delivery status.
History exposes `delivery_unsettled` and immutable `unit_id` for explicit queue and operation inspection.
This flag does not enable history resume, editing or cancellation of closed work; resume still refuses with `busy`
while retained delivery is unsettled. Close never confirms, cancels or replays that input.
Stop preserves the unit and its inspectable queue. An unused launch restarts without native resume
only with durable unused-launch proof and bounded adapter verification that its assigned native
session does not exist. It preserves the assigned ID, if any, and returns `resumed:false`.
Unknown input never grants that proof; ambiguous native storage refuses with `busy`.

Native input preserves the exact submitted text, including tabs, trailing whitespace and multiline
code. Before Enter the adapter compares its rendered projection, including supported paste summaries.
Visible changes or an unrecognized projection suppress Enter and leave the attempt unknown.
Rendered equivalence is not a receipt; delivery requires the exact native user event.
`queue ls <unit_id>` can inspect an already-closed legacy queue; history resume refuses its
pending or unknown input instead of starting another unit with detached delivery state.
Cancellation retains `result:cancelled`, `status:cancelled` and the original `message_id` on the
original send operation, so operation inspection can recover a lost cancellation response.
Successful send responses expose `operation_id` alongside `message_id`; clients retain both.

**`history ls`** — `data`: `{records:[history]}`, newest first, `--limit` default 60.

**`decisions ls`** — `data`: `{decisions:[decision]}`. `--status` default `open`. Includes `moving` and `delivery_unknown` decisions when `open` is requested.

**`decisions get <id>`** — `data`: `{decision}`. `--wait S` polls every 2 s until answered: exit 0 when answered, exit 5 `not_answered` on timeout with `data.decision` (still open). This is how `--as` askers receive answers; the first `get` that returns the answer sets `delivered_via: "poll"`. Without a host, the id is looked up locally, then across hosts.

**`dialog <target>`** (read form) — `data`: `{unit?, blocked:<blocked object §9.1> | null, screen_tail:string | null}`.
The diagnostic tail is at most 4000 characters and is separate from the human dialog text; clients
keep it behind a collapsed terminal-output disclosure.

### 6.6 Sessions

**`start [name]`** — start a managed unit in its own tmux session on the airship server.

Omitting the name uses the role's framework template (with a suffix for repeated names) or `<role>-N` under core-only policy. A transactional SQLite counter allocates unnamed starts; dry runs do not advance it. The success envelope already returns the chosen name, host, directory and resolved settings. Explicit names keep their existing collision refusal.

| Flag | Meaning |
|---|---|
| `--role orchestrator\|lane\|agent\|<framework orchestrator role>` | Default `agent`. Sets capabilities (`orchestrator`: refresh, inbox, restart; `lane`: oneshot; `agent`: none). With a framework, `--role orchestrator` also applies the framework's role named `orchestrator` (brief, kickoff) when one exists (`frameworks.md` §4.2). |
| `--runtime claude\|codex` | Default from config per role (`defaults.<role>_runtime`). `stub` only with `AIRSHIP_TEST=1` (else 2 `stub_disabled`). |
| `--host ID\|auto` | `auto` = placement over hosts that `accept` the role. Exit 3 with per-host reasons when none fits. |
| `--cwd DIR` | Working directory on the target host. Explicit empty, `~` or `~/` selects that account's home; `~/project` resolves under that destination home. Other absolute paths are unchanged and the directory must exist. The origin never expands a remote home shortcut. Default: the caller's cwd when local, else the host's checkout of the caller's repo (`frameworks.md` cwd strategies). |
| `--worktree [--base REF] [--branch B]` | New git worktree under `$AIRSHIP_HOME/worktrees/<repo>/<name>`. `--base` default: the remote's default branch. Recorded as owned (moves release it). |
| `--allow-shared-worktree` | Allow the selected directory to equal or lie inside a live unit-owned worktree on the destination host. |
| `--idle` | Start at the runtime input without a framework kickoff or first prompt. Mutually exclusive with `--prompt` and `--prompt-file`; carried through remote forwarding. Uses the selected/caller directory, without requiring a repository; a worktree is created only with explicit `--worktree`. Framework briefs, permissions and model defaults still apply. |
| `--prompt T` / `--prompt-file F` | First message. Prompt files are read on the invoking host before routing; workers receive the content. Without one, the unit starts idle at its input box. For a role with a `kickoff` template, the prompt is rendered into it as `{{goal}}` and the kickoff is sent instead. Checked against the forgery pattern. |
| `--provider ID` / `--tier T` / `--model M` / `--effort E` | Model selection. `--tier` resolves against the framework's tiers (unknown tier, or framework `none`: 4 `tier_not_found`; a broken configured framework: 14). |
| `--ctx-limit N\|PCT` | Refresh/compact point. Default from config. |
| `--weight light\|heavy` | Placement weight. |
| `--permissions ask\|auto` | Stricter than the host only; looser exits 6 `permissions_exceed_host`. |
| `--tag k=v` (repeatable) | Framework tags (`@airship_tag_<k>`). |
| `--cap +inbox,+refresh` | Add capabilities to an agent. `may_ask` can never be added to a lane. |
| `--set key=value` (repeatable) | Framework settings for this unit. |
| `--resume SID` | Start on an existing session id of that runtime. |

- Name taken on that host: 6 `already_exists`.
- Worktree planning runs on the destination host, using the selected directory as the source
  repository. The new branch defaults to `airship/<name>`; an existing branch or destination
  path is refused without overwriting it. The default base uses the locally recorded remote
  HEAD (`origin`, or the sole configured remote); when unavailable, supply `--base REF`.
  Planning pins that ref to a commit without fetching. Dry runs validate without creating
  directories, refs or operations. The writer stores the repository identity, destination,
  branch and pinned commit with the start operation before Git provisioning. Recovery accepts
  only a matching checkout; incomplete or conflicting Git effects remain inspectable and
  never trigger forced checkout, reset or deletion. Close keeps session worktrees and their
  branches, including clean checkouts; history resume uses the retained directory and ownership.
- The resolved launch directory (including the default cwd and subdirectories, with symlinks resolved) cannot be inside a live unit's recorded owned worktree. Exit 6 `worktree_in_use` names the owner and suggests `--allow-shared-worktree`. Stopped units, dead or missing panes, and completed launches do not block. `--worktree` creates its own workspace and is unaffected. This check applies only to explicit `start` folder choices; `lane`, adoption/reparenting, restart and moves retain their workspace behavior. Forwarded starts check ownership on the destination host. Dry runs perform the same check.
- `data`: `{unit:<unit>, attach:"airship attach box-a:planner", permissions:{mode, label, explanation, undo}, resolved:{model, effort, ctx_limit, sources:{…}}}`. In text mode, orchestrators started on a host that isn't `unattended` print the permission block from `config.md` §6.4.

**`adopt <pane>`** — bring a hand-started Claude or Codex pane under management (`tmux-and-decisions.md`).
- `--as NAME` default: a name derived from the pane's session. `--role` default `agent`.
- `--in-place` (default for `agent`): tag the pane where it is; nothing restarts. `--reparent` (required for `orchestrator`; `--in-place` with that role exits 2 `role_requires_reparent`): wait for ready, stop the agent, resume the same session on the airship server.
- `--wait S` (reparent): poll for readiness every 10 s up to S seconds (max 14400). Without it a busy pane exits 5 `busy`. `--force` skips the wait and loses the turn in flight.
- `--runtime-home PATH` explicitly selects an absolute runtime configuration directory (`CLAUDE_CONFIG_DIR` or `CODEX_HOME`). The directory must belong to the same UID as the verified pane/runtime and service. Exact session and process-ancestry checks still apply. The selected home is saved on the unit for observation, delivery, reparenting and move export; automatic discovery continues to use configured homes only.
- No claude/codex process or no session id: 6 `not_adoptable` with the reason.
- `data`: `{unit, target, session_id, mode:"in_place|reparent", from:{server, pane_id}}`.

**`release <target>`** — undo an in-place adopt: remove the pane options and state. Nothing is killed. `data`: `{released, pane}`.

**`send <target>`** — type a message into a unit through the ready gate (idle, no dialog, no undimmed draft).
- Exactly one of `--text`, `--file F` (`-` = stdin), `--stdin`.
- Not ready: exit 5 (`not_running`, `refreshing`, `starting`, `dialog_open`, `busy`, `draft_in_input`), unless `--queue`, which stores it in the unit's outbox (at most 20 entries, else 6 `outbox_full`) for the tick to deliver at the next ready point. A move lease always refuses with 5 `unit_moving`, including with `--queue`.
- Pending answers and an existing outbox head take priority (`busy`). A new send yields before taking the input claim, so queued producers cannot starve answer delivery.
- `--draft` types a bracketed paste without Return, through the same claim and ready gate. It returns `result: "drafted"`, performs no submission retry and cannot be combined with `--queue`. The user submits it in Terminal.
- Normal delivery is a bracketed paste then one Enter, confirmed within 5 s. Return is never retried; unconfirmed exits 5 `not_submitted` and any remaining text is left in the box (`runtimes.md` §10).
- Refused 6 `answer_forgery` if the text matches the forgery pattern (§4.2).
- `data`: `{unit, result:"sent"|"queued"|"drafted", reason, bytes, message_id, status, revision}` (`reason` is the gate's reason when queued).

**`upload <file>…`** — copy local files or directories to a host so a unit there can read them (the app uses it for files dropped on a remote unit's terminal). It runs on the invoking host: `--host` names the destination (default: the local host) and is never forwarded.
- Local destination: nothing is copied; the inputs come back as absolute paths and `dir` is `null`.
- Remote destination: the inputs are sent as one tar stream to `_upload` on that host, which extracts them into a new `$AIRSHIP_HOME/uploads/<UTC yyyymmddThhmmssZ>-<6 hex>/`. Top-level names are kept (`drop test.txt` arrives as `<dir>/drop test.txt`); a repeated name gets ` (2)`, ` (3)` before its suffix. Repeated inputs and hard-linked regular files carry independent file contents. Inside directories only regular files and directories are carried (symlinks and special files are skipped); a top-level symlink is followed. `_upload` refuses absolute names, `..`, links, devices and anything resolving outside the new dir (exit 2 `invalid_value`; nothing is kept). Each `_upload` first removes upload dirs older than 7 days.
- A missing input: 2 `upload_source_missing` (`details.path`). More than 512 MiB in total: 6 `upload_too_large` (`details.bytes`, `details.limit`); nothing is sent. Host down: 7 `unreachable`.
- `data`: `{host, dir, paths:[path]}`: `dir` is the absolute upload dir on the host (or `null`), `paths` the absolute path on the host of each input, in input order. `--dry-run` validates and sizes the inputs and returns `{host, dir:null, paths:[], bytes, names}`.

**`attach <target>`** — exec `tmux attach` (local) or `ssh -t <alias> .airship/bin/airship attach …` (remote). Inside tmux on the same server it uses `switch-client`; on a different server it exits 6 `nested_attach` unless `--nest` (attaches with `TMUX` unset). Remote attach probes the SSH-provided `TERM` with `infocmp` and exports `TERM=xterm-256color` if the entry or probe tool is unavailable. No TTY: exit 2 `no_tty`. Works on `other` rows. No envelope on success (it execs). `--dry-run` returns `{argv, env}` in an envelope instead of exec'ing (tests).

**`stop <target>`** — immediate, with no confirmation. Kill the unit's process tree; the unit stays (pane dead, `activity: stopped`) and `restart` resumes it. In-place adopted units: only the agent's process tree is killed, never the user's shell. Refused 5 `unit_moving` while leased by a move. `data`: `{unit, history_id}`.

**`restart <target>`** — respawn on the same session id with current policy flags (destination policy after a move; host policy otherwise). `--message T` is sent once ready (forgery-checked). `--fresh` starts a new session instead. `data`: `{unit, session_id, resumed:bool}`.

**`interrupt <target>`** — interrupt only the current turn through the runtime adapter,
under the input claim. Wait at most 10 seconds (including the adapter wait) for the same live
session to stop working. Returns `{unit, result:"interrupted"|"not_working"}`; never stops,
restarts or clears the conversation. An unavailable adapter capability exits 6
`interrupt_unsupported`; a still-working unit exits 5 `interrupt_timeout`. Moves and refreshes
refuse normally. Session exit/replacement exits 5 `not_running`. Dry run observes without input.
Remote targets use normal forwarding. Schema: `airship schema interrupt`.

**`queue ls|cancel|edit|reorder <target>`** — list or change the unit's durable outbox.
`send --queue` returns `result:"queued"`, `message_id`, `operation_id`, `status:"pending"` and
the queue `revision` after durable acceptance and delivery-job arming. Native delivery runs
asynchronously; this reply does not wait for input, a transcript or a model response. Inspect
the original operation and queue for later delivery or uncertainty; never resend on that basis.
List and mutations return `{unit, revision, messages:[{id,text,status,created,delivered_at?,session_id?}]}`.
Statuses are `pending`, `delivering`, `delivered` and `delivery_unknown`. The last 20 delivered
records are retained; pending capacity remains 20. The same snapshot is in `unit.queue` in status.
Delivery claims the head under the unit lock before touching the runtime; new sends cannot
jump ahead. Answers keep priority. Clients draw user feed events from the native transcript,
never by inserting an additional optimistic copy of a delivered queue row.

Mutations require `--revision N` from the last snapshot. Cancel/edit take a message id;
edit also takes `--text T`. Reorder takes every pending id exactly once, in the desired order.
A known refusal before the durable paste-request boundary returns the same accepted message and
operation to `pending`, retaining its reason and retrying only after readiness returns. A service
restart recovers only explicitly reserved, unattempted input. Any error after a native input write is attempted leaves the message `delivery_unknown`;
automatic delivery never retries it, even when the error is a tmux transport failure.
Stale revisions exit 5 `queue_changed`; delivering/delivered or unconfirmed messages cannot
be edited/cancelled (5 `queue_delivering`). Reorder also refuses while any message is in flight.
Missing ids exit 4 `queue_message_not_found`. Empty edits and forged answers refuse as for send.
A submission with unknown outcome is retained as `delivery_unknown` and never retried automatically;
check the conversation in Terminal. Active native input stays `delivering` during the five-second
receipt observation window after submit, then becomes `delivered` with an authentic receipt or
`delivery_unknown` at expiry. A terminal attribution failure becomes unknown immediately. Restart
recovers an attempted delivery as unknown without renewing the window or replaying input.
Dry run checks without writes. Schema: `airship schema queue`.

**`refresh <target>`** — request a context refresh now. Automatic handoff → clear → re-inject refuses with `busy` before native input because conversation replacement must preserve existing queue ownership and uncertain receipts. Existing handoff and input remain available. Compact-mode runtimes send `/compact` within the same conversation (`runtimes.md` §9). Requires the `refresh` capability (else 6 `no_refresh_cap`). For compact mode a closed ready gate exits 5 unless `--queue`. `data`: `{unit, mode:"compact", phase}`.

**`close <target>`** — immediate, with no confirmation. Archive to history and remove the unit (kills it if alive). Resumable via `history resume`. `data`: `{history:<history>}`.

**`rename <target> <new>`** — renames the tmux session, state and unit dir. Refused while moving. `data`: `{unit}`.

**`auto <target> on|off`** — `off` disables tick nudges and restarts for the unit; answer delivery continues. `data`: `{unit, auto}`.

**`history resume <id>`** — start a new unit on the archived session id (`--as NAME` default: the original name). `data`: as `start`.

**`history forget <id>`** — delete a record. `data`: `{forgotten}`.

**`reap`** — close finished oneshot units and dead agent panes into history (never frozen move sources). `--dry-run` lists them. `data`: `{reaped:[target], skipped:[{unit, reason}]}`.

### 6.7 Lanes

`start --role ROLE` defaults to the local host, including framework lane-kind roles.
Use `--host auto` for capacity-based placement, or `--host ID` for one destination.
Forwarded launches stay on that destination and never reconsider unrelated hosts.
A rejected placement names its host and suggests `--host auto`; when the host does not accept the role, the hint also lists the hosts that do.
`no_capacity` details retain `hosts` (host-to-reason mapping) and add `capacity`
(host-to-capacity mapping). Each capacity includes slot totals, heavy-slot totals,
and `occupants:{units_by_role,reservations}`. Unit entries carry name, weight,
in-place status and origin; reservations include name, role, weight and expiry.
Dry-run slot preflight rows expose the same capacity under `detail`, with the host id.

**`lane <role> <ref>`** — compile a framework role into a start (`frameworks.md`). Options: `--tier T`, `--weight light|heavy`, `--host ID|auto` (default `auto`), `--runtime`, `--provider`, `--model`, `--effort`, `--permissions`, `--set k=v`, `--prompt T`, `--name NAME` (override the name template), plus the role's declared flags (e.g. `--draft`, `--prs 12,15`). The ref is validated against `ref.pattern` (else 2 `invalid_ref`).
- Unknown role, or framework `none`: 4 `role_not_found`, with hints for `lane run` and `start --worktree`. A broken configured framework: 14 (`framework_missing|framework_invalid|framework_incompatible`).
- Role hook failure: 14 `framework_hook_failed`. A deliberate `refuse` from the role hook: 6 `role_refused`.
- A command the role needs (`requires.commands`) missing on the target host: 6 `requirement_missing` with its remedy.
- `requires_unattended: "required"` on a host not in `unattended`: 6 `needs_unattended`.
- `data`: as `start`, plus `{role, ref}`. The text launch line ends with `· asks first`, `· auto-review` or `· FULL ACCESS`.

**`lane run <name> -- ARGV…`** — run a plain command as a oneshot lane (runtime `null`; activity from the screen). Placement options: `--host`, `--weight`, `--tag`. Never an orchestrator.

**`lane ls|stop|reap`** — aliases of `ls --role lane`, `stop`, `reap --role lane`.

### 6.8 Decide

**`ask`** — file a decision.
- `--question` (≤200), `--rec` (required, ≤600; must be correct if accepted verbatim), `--option O` (repeatable, ≤6, each ≤200), `--context C` (≤400), `--as LABEL` (`^[a-z0-9][a-z0-9_.-]{0,31}$`).
- Policy per §4.2. Emits a `decision` event (`tmux-and-decisions.md` §5).
- `data`: `{decision:<decision>, delivery:"pane"|"poll", hint}`. `hint` for inbox units: "the answer arrives as a message starting with [answer d-…]"; for `--as`: `airship decisions get d-… --wait 3600`.

**`answer <id>`** — operator only.
- Exactly one of `--text T`, `--accept` (the recommendation, verbatim) or `--choose N` (option N, verbatim). External callers must pass `--operator`. Without a host, the id is looked up locally, then across hosts; found on two hosts: 9 `ambiguous`.
- Re-answering an unknown native delivery: 5 `decision_delivery_unknown`; check Terminal and explicitly resolve, never retry input. Reads reconcile late runtime evidence first.
- Already answered: 6 `already_answered` (follow up with `send`). `moving` decision: 5 `decision_moving` (retry after the move; the app queues it).
- After the record is written, delivery is tried once at once (`tmux-and-decisions.md` §3.5). `data`: `{decision, delivery:"sent"|"queued"|"poll"|"unconfirmed", reason}` (`queued`: a later channel delivers it; `reason` says why it wasn't sent now). After attempted input, the command observes confirmation for a total grace of up to 10 seconds from the attempt, including the adapter's submit wait. A confirmed answer returns `sent`. Otherwise it succeeds with `unconfirmed`: the answer is saved, input may have landed, and it will never be typed or submitted again. This is an acknowledgement of the saved answer, not an assertion of delivery or a failure inviting a retry. Later evidence can still reconcile it.

**`decisions resolve <id> --operator`** closes a `delivery_unknown` record as `resolved` after the operator checks Terminal. It sends no input, retains the answer and uncertainty, and never claims confirmed delivery. Repeating it succeeds without changes; other states exit 5 `decision_not_unknown`. Agents exit 6 `operator_only`; missing `--operator` exits 2. `data`: `{decision}`.

`decisions ls` defaults to open attention items, including `moving` and `delivery_unknown`; `--status delivery_unknown|resolved|answered|all` filters explicitly. Status includes uncertain records until confirmed or resolved. Answer, decision reads, both ticks and submit hooks reconcile late evidence against the original attempt. `decisions get --wait` returns 5 `decision_delivery_unknown` for remaining uncertainty, with the decision and recovery hint; resolved records return without changing delivery.

**`answer --accept-all`** — accept the recommendation on every open decision (uncertain deliveries are excluded) on the target hosts, or only `--ids`, or only one `--asker`. `data`: `{answered:[id], skipped:[{id, reason}]}`; exit 8 if some failed.

**`dialog <target> --choose N --fingerprint F`** — operator only. Re-captures before every key,
checks the fingerprint, navigates from the live highlighted row through the runtime adapter, and
sends one Enter. Never types a digit. Confirms closure within 3 s; persists a pane/session-scoped
receipt so the same choice retried after closure succeeds without input. Closure before submission
without a matching receipt exits 5 `dialog_closed`; a different live fingerprint exits 5
`dialog_changed`; no supported highlighted menu exits 5 `dialog_unanswerable`; unconfirmed
submission exits 5 `dialog_unconfirmed`. An unconfirmed Enter is observed on retry, never resent.
These errors include a read/attach recovery hint. A different choice after closure cannot reuse
a receipt. An `other` row needs an in-place adopt first (6 `not_managed`).
`data`: `{unit, result:"chosen", chose:N, option, cleared:true}`. Dry-run validates without input or receipts.


### 6.9 Move

Protocol, check catalogue and app flow: `moves.md`. All targets accept `other` rows (adopt in place first).

**`move <target> --to HOST|auto`**

| Flag | Meaning |
|---|---|
| `--when idle\|now` | Default `idle`: wait for the unit's next idle point (up to `moves.idle_wait_s`). `now`: interrupt; the in-flight turn re-runs on the destination. Hard waits (merge, dialog, refresh, irreversible commands) hold either way. |
| `--after-blockers` | Wait for declared blockers and shared stacks instead of failing. |
| `--leave ID[,ID]` | Turn leavable fails into warns (recorded in the manifest and the resume prompt). |
| `--carry auto\|resume\|handoff` | Session strategy. `resume` forces exact resume (handoff becomes a fail). |
| `--model M`, `--effort E`, `--ctx-limit N` | Override on the destination (needed when an explicit model is missing there). |
| `--rename NEW` | Destination name when taken. |
| `--workspace PATH` | New or empty destination checkout folder, resolved and checked on D. Accepts an absolute path or `~/` under the destination home or temporary root. Omit for the managed checkout. Also accepted by `move check`; checks never create folders. |
| `--note TEXT` | Added to the resume prompt (forgery-checked). |
| `--strict` | Every warn becomes a fail. |
| `--detach` | Return at once with `{move_id, log}`, exit 0. Forced when a unit moves itself. |

- Runs the same preflight as `move check`; any fail → exit 6 with `error.details.report`, nothing touched.
- The driver is a durable service job; the foreground command follows committed events. Ctrl-C detaches (the move continues).
- `data` on success: `{move_id, unit, from, to, outcome:"moved", target, session_id, seconds, phases:[{name, ms}], report, notes:[string], left_behind:[{path, why}]}`.
- Failure exits per §3.3.

**`move check <target> --to HOST|auto|all [--workspace PATH]`** — read-only preflight. See §9.9.

**`move ls`** — `data`: `{moves:[{id, unit, from, to, phase, state:"active|rolled_back|frozen|release_pending|done", outcome, started, updated, failed_phase, error, hint}]}`. Default shows active and attention records; `--recent` adds the last 7 days. Failed phases retain their original error and remedy after recovery, including when the source remained running and its authoritative record was cancelled.

**`move show <id>`** — `data`: `{id, src_record, dst_record, report, events:[{ts, host, phase, status, msg}], phases:[{name, ms}], recovery:[{label, command}]}`.

**`move wait <id>`** — follow until terminal; exits with the move's terminal code; `--timeout` → 13.

**`move resume <id>`** — idempotent continue-or-finish from the two host records. Another live driver holds the lease (beat younger than 120 s, pid alive) → 13 `move_lease_held` with hint `move wait <id>`, unless `--take-over`.

**`move cancel <id>`** — before freeze only; exit 5 `move_cancelled` for the move's own waiter, 0 for the cancel command. After freeze: 6 `past_freeze` with hint `airship move rollback <id>`.

**`move rollback <id>`** — plain form needs the destination's abort confirmed. `--dest-down=HOST` is operator-only and refused in managed panes; if that host later reports a live copy, a reconciliation decision is filed.

**`evacuate <host>`** — move every movable unit off a host.
- `--to h1,h2|auto`, `--when idle|now` (`now` is operator-only: refused from units, needs `--operator` from an external caller), `--only a,b`, `--include-orchestrators`, `--after-blockers`, `--parallel N` (default `moves.parallel_per_dest`), `--dry-run` (plan only).
- `data`: `{plan:[{unit, to|null, reason}], units:[{unit, to, exit, move_id, outcome, hint}]}`. Exit rollup per §3.3.

### 6.10 Runner command: `exec`

Used by framework runners inside lane panes to run one agent turn headless (`frameworks.md` §7.2).

```
airship exec [--key K] (--prompt-file F | --prompt T) [--access read|write]
             [--runtime R] [--provider ID] [--model M] [--effort E] [--last-message F] [--again] [--json]
```

- Refused 6 `exec_outside_runner` unless `AIRSHIP_SPEC` is set and points at a live unit's `spec.json`.
- A key with an unfinished session resumes it; a finished key returns the recorded result unless `--again`.
- `data`: `{key, runtime, session_id, exit, last_message, denied:[string], resumed:bool}`.

---

## 7. Discovery commands

### 7.1 `guide`

Renders the agent-facing guide (≤ 300 lines) from `airship/data/guide.md.tmpl` with live data: hosts and their permission modes, roles, tiers, configured models, the caller's identity and the rules in §4.2.

- `--for auto` (default) picks from `whoami`: `orchestrator` for inbox units, `lane` for lanes, `external` otherwise.
- `--format md` (default) markdown; `skill` a `SKILL.md` with frontmatter (what `skill install` writes); `agents-md` a short snippet for an `AGENTS.md`/`GEMINI.md`.
- Text mode writes the guide to stdout. JSON mode: `data`: `{for, format, text, generated_from:{version, framework}}`.
- Content is fixed by section: what airship is (3 lines), who you are (whoami), the commands for your role, the rules (use `send`, never raw `tmux send-keys`; lanes end with `BLOCKED:` lines; answers arrive as `[answer <id>]`; never answer decisions), exit codes worth handling (3, 5, 6, 10–13), and where to learn more (`commands --json`, `help <cmd>`).

Managed units learn about it through their brief (all runtimes) and, for hook runtimes, one SessionStart line.

### 7.2 `commands` and `help`

`commands` lists the public catalog; `--all` adds runner and internal commands. `help <command…>` returns one entry (text mode: argparse-style help).

```json
{"version":"1.0.0","schema":"airship/v1",
 "global_flags":[{"name":"--json","type":"bool","help":"JSON envelope on stdout"}],
 "commands":[{
   "path":["move","check"],"usage":"airship move check <target> --to HOST|auto|all [--workspace PATH] [--when idle|now] [--leave ID,…] [--fresh]",
   "summary":"Read-only move preflight","group":"move",
   "args":[{"name":"target","flags":[],"type":"target","required":true,"repeatable":false,"dynamic_choices":"units","help":"[host:]name or pane"},
           {"name":"to","flags":["--to"],"type":"string","required":true,"dynamic_choices":"hosts+auto+all","help":"destination"}],
   "effects":"read","agent_safe":true,"operator_only":false,"scope":"controller","streaming":false,"envelope":true,
   "output_schema":"move-report","exits":[0,4,6,7,9],"internal":false}]}
```

- `type` ∈ `string int bool target host duration tokens enum json path argv`.
- `dynamic_choices` ∈ `hosts units panes roles tiers runtimes models decisions moves`; `commands --json` expands them inline as `choices` with the live values.
- `exits` lists every code the command can return besides 1 and 2.

### 7.3 `schema`

`schema` with no name: `data`: `{schemas:[name]}`. `schema <name>`: `data` is the JSON Schema (draft 2020-12) document; `--raw` prints the bare document with no envelope.

Names: `envelope`, `event`, `error-codes`, `status`, `host`, `unit`, `other`, `decision`, `history`, `blocked`, `check`, `models`, `models-defaults`, `tiers`, `roles`, `framework-describe`, `move-report`, `move-result`, `move-show`, `manifest`, `config`, `framework`, `hook-events`, `commands`, `whoami`, `audit`, `mobile`. Every read command's `output_schema` is one of these; `tests/test_contract.py` validates real outputs against them.

### 7.4 `whoami`

```json
{"caller":{"kind":"unit","unit":"planner","host":"box-a","role":"orchestrator","source":"pane","pane":"%3","server":"airship","client":"cli"},
 "caps":{"refresh":true,"inbox":true,"restart":true,"oneshot":false},
 "may":{"ask":true,"ask_as":false,"answer":false,"start":true,"send":true,"move":true,"change_permissions":false},
 "host":{"id":"box-a","permissions":{"mode":"ask","label":"Asks first"}},
 "framework":{"identity":"default@1.0.0+3c9e…","warnings":[]},
 "guide":"airship guide --for orchestrator"}
```

- Verified external callers: `caller` = `{kind:"external", host, client, tty, ssh_client, source:"none"}`; `may.ask` false, `may.ask_as` true, `may.answer` "with --operator".
- `verified` is additive and records provenance verification; unverified external kind has no operator authority. `source` ∈ `pane ancestry env forwarded none` (§4.1), with hints never granting authority. `client` ∈ `cli app` (`AIRSHIP_CLIENT`).

---

## 8. Commands outside the envelope

| Command | Output | Exit |
|---|---|---|
| `hook <runtime> <event>` | Reads the runtime's native hook JSON on stdin; writes the runtime's native response JSON (block decision, `additionalContext`) or nothing. Inert (no output) unless the session belongs to a unit with hooks. `runtime` ∈ `claude`, `stub`. Claude events: `SessionStart`, `UserPromptSubmit`, `Stop`, `StopFailure`, `Notification`, `PreCompact`, `SessionEnd`. The internal `StatusLine` event collects local limits and chains `--statusline-command` with the original stdin; it forwards stdout/stderr and the chained exit status. | lifecycle hooks always 0; `StatusLine` preserves the user command exit status |
| `attach` | Execs tmux or ssh. Errors before the exec use the normal envelope/stderr rules. | tmux's |
| `_move send <id>` / `_move recv <id>` | `send` writes the raw tar stream to stdout (errors on stderr). `recv` reads the stream on stdin and prints a normal envelope when it ends. | 0 or non-zero / per envelope |
| `_stub-tui` | The scripted fake TUI (the `stub` runtime; with `--emulate claude\|codex`, the fake CLIs of the test harness). | its own |

Every other internal command (`tick`, `_clear`, `_finish`, `_rehydrate`, `_host apply`, `_upload`, the other `_move` ops) uses the envelope and `--json`, and is idempotent per id.

---

## 9. Output shapes

All fields optional to readers (§2.3). Timestamps are Unix seconds (int). Sizes in bytes unless the key ends in `_mb`/`_gb`. Token counts are ints.

### 9.1 Shared objects

**unit**

```json
{"id":"box-a:planner","name":"planner","host":"box-a","role":"orchestrator",
 "caps":{"refresh":true,"inbox":true,"restart":true,"oneshot":false},
 "runtime":"claude","server":"airship","socket":"/tmp/tmux-1000/airship","target":"planner:0","pane_id":"%3",
 "origin":"launched","activity":"working","reason":"running tests","since":1792000000,
 "blocked":null,"last_message":"Opened PR for the login fix.",
 "session_id":"5b7e…","model":"<model>","model_source":"config:models.claude.orchestrator","model_warning":null,
 "effort":"high","tier":"balanced","weight":null,
 "ctx_tokens":182000,"ctx_window":1000000,"window_source":"observed","ctx_limit":700000,"ctx_limit_source":"derived:70%",
 "permissions":{"mode":"ask","read_only":false,"source":"host","matches_host":true,"exceeds_host":false,"pending":null,"degraded":null},
 "pending":null,"auto":true,"parent":null,"dir":"/home/you/.airship/worktrees/app/planner","started":1791990000,
 "tags":{},"framework":{"chips":[{"text":"3 merged/2h","tone":"ok"}],"data":{}},"result":null,
 "caps_reason":null,"refresh":{"phase":"","cooldown_until":null},
 "move":null,"moved_from":null,"moved_at":null,"move_notes":[]}
```

- `activity` ∈ `starting working needs_you asked idle shell running refreshing stopped done failed moving unknown`. `shell`/`running` occur only for command lanes (`runtime: null`) and `other` rows; `unknown` means nothing readable (degraded, never an error).
- `wait_reason` is the blocking prompt text when activity is `needs_you`, otherwise null. It accompanies `reason` and `blocked` on unit rows in ls, show and status, including app feed frames. Recognized blocking screens take precedence over working hooks and transcripts.
- `owns_worktree` is a boolean identifying an owned checkout; clients must not infer ownership from activity or screen text.
- `origin` ∈ `launched adopted moved`. `role` ∈ `orchestrator lane agent`.
- Unit `window_source` ∈ `observed roster config id assumed unknown`. An exact-session runtime observation takes precedence over the model roster and adapter assumption; `unknown` means no window could be resolved. Derived context limits follow the resolved window; valid explicit token limits retain their value.
- `result` (lanes): the runner's `result.json` (`frameworks.md` §7.1).
- `move`: `{id, role:"source|dest", phase, peer, state:"active|rolled_back|frozen|release_pending|done", outcome, failed_phase, error, hint, warnings:[], since}` (`moves.md` §17.3).
- `pending`: `{model?, effort?, ctx_limit?, permissions?, apply}` for changes waiting on `--apply idle|next-restart`.

**blocked** (`activity: needs_you` from a dialog)

```json
{"kind":"permission","text":"Bash(rm -rf dist) — Do you want to proceed?",
 "options":["Yes","Yes, and don't ask again for rm commands in this project","No"],
 "fingerprint":"9f2c…","since":1792000123,"source":"hook|session|screen"}
```

`kind` ∈ `permission question bypass_confirm trust login picker`. Login, trust, bypass confirmation
and picker screen text contains only matching dialog lines, never an arbitrary screen suffix.

**other** (a pane airship doesn't manage)

```json
{"id":"default:%7","server":"default","socket":"/tmp/tmux-1000/default","target":"web:1.0","session":"web","window":1,
 "pane_id":"%7","pane_pid":4242,"name":"node","command":"node","cwd":"/home/you/src/app",
 "runtime":null,"session_id":null,"activity":"running","activity_reason":"node","activity_since":1792000000,
 "last_line":"ready on :3000","blocked":null,"permissions":null,
 "adoptable":{"in_place":false,"reparent":false,"reason":"no claude or codex process"}}
```

**decision**

```json
{"id":"d-7f3a2c91be04","host":"box-a","asker":{"kind":"unit","unit":"planner"},
 "created":1792000000,"status":"open","moving_from_status":null,"moving_to":null,
 "question":"Ship the retry change behind a flag?","recommendation":"Yes, default off; flip after one day of green runs.",
 "options":["Yes, default off","No, ship it on"],"context":"",
 "answer":null,"answered":null,"answered_by":null,
 "delivery":"pane","delivered":false,"delivered_at":null,"delivered_via":null,
 "asker_live":true,"age_s":120}
```

- `asker` = `{kind:"unit", unit}`, `{kind:"external", label, caller_host, via_unit}` (`via_unit` is set when a plain agent asked with `--as`), or `{kind:"core", label}` (core's own decisions, e.g. move reconciliation).
- `status` ∈ `open answered moving delivery_unknown resolved`. `delivery` (how the answer will reach the asker) ∈ `pane poll`. `delivered_via` (which channel did) ∈ `send hook_stop hook_session_start tick poll`.
- `delivery_unknown` means native input may have arrived; `delivered:false` never authorizes replay. Optional `delivery_pending:true` means the 10-second observation grace is still open; clients show “Confirming answer…” and disable answering. After grace, `delivery_hint` directs the operator to Terminal. `delivery_error` optionally retains the cause, and `delivered_at`/`delivered_via` describe the attempted native send. Late confirmation changes the record to `answered` with `delivered:true`, clears uncertainty metadata, and removes it from status attention cards. `resolved_at` records explicit closure without delivery confirmation. Host-local `delivery_attempt` bookkeeping is not part of the public decision shape.
- `answered_by` = `{kind:"operator", client:"app|cli", host, tty?, ssh_client?}`.

**history**

```json
{"id":"h-0c1d2e3f4a5b","host":"box-a","name":"build-42","role":"lane","runtime":"codex","cwd":"/home/you/.airship/worktrees/app/build-42",
 "session_id":"01a1…","started":1791990000,"closed":1792000000,"exit":0,"last_line":"PR opened",
 "model":"<model>","tags":{},"origin":"launched","moved_to":null,"move_id":null,"adopted_as":null,"resumable":true}
```

**check** — one shape for `doctor`, `host check`, `framework validate` and `move check`. Framework hook results (`{id, status, message, remedy}`) are normalized into it.

```json
{"id":"dest.permissions","area":"dest","level":"warn","title":"box-b asks before tools",
 "detail":"This lane ran with Full Access on box-a. On box-b it will stop at permission prompts (shown as needs-you).",
 "remedy":"Turn on Full Access for box-b, or move to a Full Access host.",
 "command":["airship","host","set","box-b","--permissions","unattended","--confirm","unattended box-b"],
 "operator_only":true,"leavable":false}
```

`operator_only` (optional, default false) marks a remedy command an agent may see but cannot run.

`level` ∈ `pass info warn wait fail`. A report's `verdict` is `fail` > `wait` > `warn` > `ok`.

#### Always-on Mac doctor rows

`doctor` and that host's `host check` include these rows only on macOS. Read-only
`pmset -g`, `pmset -g batt`, `fdesetup status` and (for the launchd backend)
`defaults export /Library/Preferences/com.apple.loginwindow -` probes run with stdin
closed and a five-second timeout each. They never run sudo, prompt or change settings.
The commands below are advice for the operator.

| Id | Title | Finding level and condition | Remedy |
|---|---|---|---|
| `power.sleep` | Never sleeps / Sleeps when idle | warn when the system `sleep` value is not 0 (display sleep is separate) | `sudo pmset -a sleep 0` |
| `power.autorestart` | Restarts after power loss / Doesn't restart after power loss | warn when `autorestart` is not 1 | `sudo pmset -a autorestart 1` |
| `power.womp` | Wakes for network access / Doesn't wake for network access | info when `womp` is not 1 | `sudo pmset -a womp 1` |
| `power.filevault` | FileVault unlock needed after restart | warn when FileVault is on | unlock it after each restart (for example over Screen Sharing), or turn FileVault off with `sudo fdesetup disable` if you accept the risk |
| `scheduler.login` | Logs in automatically after restart / Doesn't log in automatically after restart | warn when the scheduler backend is launchd and `autoLoginUser` is absent or names another user | turn on automatic login in System Settings → Users & Groups, or log in after each restart (FileVault prevents automatic login) |

FileVault's detail explains that after a power loss the Mac waits at the FileVault
unlock screen and airship can't restart work. The login detail explains that after
a restart airship's services stay stopped until this user logs in: the scheduler
and tmux service use launchd's `gui/<uid>` login session, so ssh alone is insufficient.

An `InternalBattery` in `pmset -g batt` identifies a portable Mac. Its findings use
info instead of warn, with the same text and remedies. Correct settings emit pass
rows with no remedy, including on laptops; FileVault off passes with the title
"FileVault permits unattended restart". The login row is omitted for other backends.

A failed or unparseable probe emits one info row without a remedy: `power.battery`
for battery detection, `power.settings` for an unreadable power-settings listing,
`power.filevault` for FileVault, or `scheduler.login` for automatic login. Other
probes still report their findings. A malformed individual power value (or a missing
power value) uses its usual id with info and "Setting could not be read". Titles
state the observed fact; unreadable settings never claim a passing condition. Probe
failures never make doctor fail. If battery detection fails, other findings retain
their desktop levels because portability could not be established.

**chip** — `{text, tone:"ok|warn|bad|info|muted", url?, hint?}`.

### 9.2 `status`

```json
{"ts":1792000200,"hosts":[{
  "id":"box-a","label":"Box A","reachable":true,"stale_s":0,"ts":1792000199,"version":"1.0.0","os":"linux",
  "metrics":{"cpus":8,"load1":2.1,"mem_gb":16,"mem_free_pct":41,"disk_free_gb":120.5,"chip":"…"},
  "capacity":{"slots":4,"used":2,"heavy_slots":2,"heavy_used":1,"reserved":0,"accepts":["orchestrator","lane","agent"],"tags":["docker"],"min_free_pct":15},
  "permissions":{"mode":"ask","label":"Asks first","changed_at":1791000000,"changed_by":"operator (cli)","previous":"unattended",
                 "policy_stale":false,"supported":{"claude":["ask","auto","unattended"],"codex":["ask","unattended"]},"degraded":{}},
  "tmux":{"version":"3.5","server":{"socket":"/tmp/tmux-1000/airship","running":true,"pid":812,"hosted_by":"systemd","service":"airship-tmux","rehost_pending":false},
          "watched":[{"name":"default","socket":"/tmp/tmux-1000/default","running":true,"panes":6}]},
  "units":[], "other":[], "decisions":[], "history":[], "moves":[], "events":[],
  "framework":{"identity":"default@1.0.0+3c9e…","chips":[],"data":{},"errors":[],"warnings":[],"stale_s":0},
  "roster_at":1791999800,"config_stale":false,"truncated":false,"error":null}]}
```

- `units[]` are unit objects; `other[]` other rows; `decisions[]` open and moving decisions on that host; `history[]` the 20 newest records; `moves[]` in-flight and attention move records (`move ls` shape); `events[]` the newest notification events (at most 50, each with the host's monotonic `seq`; shape in `tmux-and-decisions.md` §5.1), which clients dedupe by `seq`.
- `config_stale` is true when the controller holds a config change this host hasn't received (`config.md` §5.2).
- Unreachable host: `{id, label, reachable:false, stale_s, error:{code, message}}` plus the last cached copy of the other fields when one exists.
- Answered command failure: the same fields with `reachable:true` and the original command error; returned partial fields take precedence over cached fields. A non-null `error` means status collection failed even when the host is reachable.
- `--brief`: each host carries only `id, label, reachable, version, metrics, capacity, permissions`.

### 9.3 `ls`

```json
{"units":[<unit>…],"other":[<other>…]}
```

- Flattened across hosts (each unit carries `host`), sorted by host order then name.
- `other` only with `--other`. Dead and stopped units are included unless filtered; `--dead` returns only those.
- Text mode: one line per unit — `host  name  role  runtime  activity  model·effort  ctx  chips`.
- Text `other` rows in `ls`, `status` and `status --watch` show the detected `runtime`, falling back to `command` only when no runtime is detected.
- A recent failed move retains the source activity and appends `move failed: <reason>`; the unit's `move.error`, `move.failed_phase` and `move.hint` retain the cause and remedy. An untouched source whose move failed before freeze uses the `rolled_back` attention state while its source move record is `cancelled`.

### 9.4 `show`

```json
{"unit":<unit>, "exit":null, "finished":null,
 "spec":{"runtime":"codex","role":"lane","cwd":"…","model":"<model>","model_source":"tier:balanced","effort":"medium",
         "ctx_limit":280000,"mode":"tui","tags":{},"owns_worktree":true,"branch":"airship/build-42","prompt_file":"…"},
 "decisions":[<decision>…],
 "exec":{"agent":{"runtime":"codex","session_id":"01a1…","finished":null,"exit":null,"denied":[]}},
 "result":null,
 "paths":{"unit_dir":"/home/you/.airship/units/build-42","state":"/home/you/.airship/state/build-42.json","handoff":"/home/you/.airship/units/build-42/handoff.md","log":"…"},
 "history":[<history>…]}
```

`decisions` are the open ones this unit asked; `history` are previous sessions with the same name (≤ 5).

The resumable `spec` retains `ctx_limit_source` alongside its resolved token count.
An optional `context_snapshot` carries the exact-session window on resume. Derived
sources retain their percentage across adoption, reparenting and subsequent launches;
absolute operator inputs retain their explicit, environment or config source (config.md §7.2).

### 9.5 `decisions ls` / `decisions get` / `history ls`

- `decisions ls`: `{decisions:[<decision>…]}`, oldest first (the inbox order). With `--host all`, every host's decisions with `host` set.
- `decisions get`: `{decision:<decision>}`.
- `history ls`: `{records:[<history>…]}`, newest first.

### 9.6 `models ls` / `models defaults`

```json
{"hosts":[{"id":"box-a","runtimes":{
  "codex":{"installed":true,"version":"…","logged_in":true,"roster_at":1791999800,"roster_source":"debug models",
           "default_model":"<model-a>","default_source":"runtime config",
           "models":[{"id":"<model-a>","label":"…","window":500000,"max_window":500000,"window_source":"roster","compact_pct":90,
                      "efforts":["low","medium","high"],"default_effort":"medium","hidden":false,"priority":1,"sources":["roster"],
                      "default_for":[{"role":"lane","source":"config"}]}]},
  "claude":{"installed":true,"version":"…","logged_in":true,"roster_at":1791999800,
            "default_model":null,"default_source":"runtime default",
            "models":[{"id":"<alias-a>","window":200000,"window_source":"assumed","efforts":["low","medium","high","max"],
                       "sources":["alias"],"last_seen":null,"default_for":[]}]}}}]}
```

- Unit `window_source` ∈ `observed roster config id assumed unknown`; model-roster `window_source` ∈ `roster config id assumed`. `sources` ⊆ `roster alias settings observed config`.
- A model configured but absent from the roster still appears, with `sources:["config"]` and a `warnings[]` entry `model_unverified`.

`models defaults`:

```json
{"host":"box-a","role_runtimes":{"orchestrator":"claude","lane":"codex","agent":"claude"},
 "runtimes":{"claude":{"orchestrator":{"model":null,"effort":null,"ctx_window":200000,"ctx_limit":140000,
                                       "sources":{"model":"runtime default","effort":"none","ctx_limit":"derived:70%"}},
                       "lane":{…},"agent":{…},"default":{…}},
             "codex":{…}}}
```

### 9.7 `framework describe`

```json
{"identity":"default@1.0.0+3c9e…","source":"builtin","extends":[],
 "roles":[{"name":"build","kind":"lane","summary":"Implement an issue on a fresh branch and open a PR",
           "ref":{"type":"issue","pattern":"^[0-9]+$","help":"issue number"},
           "flags":[{"name":"draft","type":"bool","help":"open the PR as draft"}],
           "default_tier":"balanced","weight":"heavy","runtime":"codex","requires_unattended":"no"}],
 "tiers":[{"name":"balanced","use":"routine features with a clear spec","effort":{"claude":"medium","codex":"medium"},"model":{"claude":null,"codex":null}}],
 "settings":[{"key":"merge.mode","type":"string","default":"auto","value":"auto","enum":["auto","ask"],"description":"…"}],
 "ticks":[{"id":"stall","every_minutes":10,"enabled":true}],
 "warnings":[]}
```

Under `none`: `{identity:"none@1.0.0+…", roles:[], tiers:[], settings:[], ticks:[]}`. The same shape appears in `frameworks.md` §11.

Unit `permissions.mode` is the applied launch mode; `read_only` records whether file-write narrowing
was applied. These values persist until the next launch, even when the host policy or role changes.
On `ask` and `auto` hosts, role read access resolves to `mode: "ask", read_only: true`.
On `unattended` launches, role `allow` narrowing is ignored (only `write_dirs` still adds directories) and `read_only` is false.

### 9.8 Host permissions (in `status`, `host show`)

Shape as `status.hosts[].permissions` (§9.2). Unit-level shape is `unit.permissions` (§9.1); `source` ∈ `host unit observed` (`observed` = read from the argv of adopted units and `other` rows).

### 9.9 `move check`

Single destination:

```json
{"verdict":"warn","unit":"box-a:fix-login","from":"box-a","to":"box-b","when":"idle",
 "plan":{"session":{"runtime":"codex","strategy":"resume","id":"01a1…","bytes":2211840},
         "workspace":{"mode":"git-owned","branch":"fix-login","head":"1a2b3c4d5e6f",
                      "lands_at":"/home/you/.airship/worktrees/app/fix-login","path_map":{},
                      "repo":"mirror clone from github.com/you/app","history":"thin","history_mb":0.3,
                      "carry":{"commits":3,"staged":2,"unstaged":5,"untracked":12,"ignored":4,"mb":1.8,"ignored_examples":[".env",".env.local"]},
                      "not_carried":[{"path":"web/node_modules","why":"rebuilt"}],"left_behind":[]},
         "stops":["pnpm dev (port 3000)"],"waits_for":["idle (up to 4h)"],
         "model":{"value":"<model>","source":"tier:best","changed":false},
         "permissions":{"source":"unattended","dest":"ask"},"decisions":0,"estimated_seconds":35},
 "checks":[<check>…]}
```

`--to all`: `{"unit":…,"from":…,"source":{"checks":[…]},"hosts":{"box-b":{"verdict","headline","lands_at","checks":[…]},"box-c":{…}}}`. `--to auto`: the single-destination shape plus `considered:[{host, verdict, headline}]`.

`move check` exits 0 whatever the verdict (it is a read); the verdict is in `data`. Exits 4, 7 and 9 apply to the target and hosts themselves.

---

## 10. Catalog invariants (tested)

1. Every command in this spec has exactly one `CommandSpec` and one handler; an exhaustive native dispatcher and contract check verify every handler.
2. `help`, `commands --json`, `guide`, clap and `docs/cli.md` are generated from the catalog; `test_catalog_drift.py` diffs them.
3. Every read command's output validates against its `output_schema`, in the e2e harness, under frameworks `default`, `none` and a deleted `default`.
4. Every exit a command returns in tests is in its `exits` list; every `error.code` seen is in §3.2 under the kind matching its exit.
5. With stdin closed and no TTY, no command blocks waiting for input.
6. Operator-only commands are refused from a managed pane even with `AIRSHIP_UNIT` unset (ancestry check) and even with `--operator`.


## 11. Usage

`airship usage [--host ID|all] [--json]` is a read-only, agent-safe command. Default: local
host. `--host all` uses standard parallel transport aggregation; failed hosts return exit 8
with successful `data.hosts[]` retained and errors in `error.details.hosts`. No provider APIs,
credential stores or auth probes are used. Claude snapshots arrive through the per-unit
statusline wrapper (runtimes §17), then usage reads only the sanitized local state. Text shows percentages, window lengths, relative
and absolute UTC resets, freshness and retained-session token counts.

`data.hosts[]` contains `id`, `accounts[]`, `units[]`, `tokens`, `tokens_complete`,
`scope:"retained_sessions"` and latest source `observed_at`. The same object appears as optional
`status.hosts[].usage`; brief status omits it. Schema: `airship schema usage`.

Accounts have `runtime`, nullable `account`, `plan`, source `observed_at`, `source`, and
`windows[]`. Windows have `id`, nullable `used_percent`, `reported_used_percent`,
`window_minutes`, epoch-second `resets_at`, source `observed_at`, `freshness` and `state`.
Freshness is `fresh`, `stale` (older than 15 minutes or more than a minute in the future), or
`unknown`. State additionally permits `reset_passed`; then `used_percent` is null while the
original percentage remains in `reported_used_percent`. A reset never implies zero usage.
Window IDs include the runtime's quota bucket and window name. Percentages are snapshots of
shared account quotas and must never be summed across hosts or windows.

Units carry `unit`, `runtime`, `session_id`, nullable `tokens` and source `observed_at`.
Host tokens sum known unique runtime/session pairs retained in local state and history,
excluding moved-away history. `tokens_complete:false` marks missing totals. All missing totals
produce null, including an empty host. Counts are cumulative session tokens, including cached
input where reported, rather than money or current-window quota consumption. A resumed or
moved session includes its earlier tokens; these are not host-attributed billing totals.
Purged sessions, separate child sessions and unrecorded one-shot executions are not included.

## 12. Custom providers

The catalog exposes `providers add|ls|rm|key|test|models`. See config.md §9 for
metadata, credential storage, host overlays and exact request behavior. `add` and
`rm` run on the controller; `--host` selects their host overlay and host-local
credential. `ls`, `key`, `test` and `models` use normal remote transport. `key`
requires exactly one of `--stdin` or `--remove`. No command accepts a key in argv.
`add`, `rm` and `key` are operator-only; none prompts.

`start`, `lane`, `exec`, `set` and `models use` accept `--provider ID` alongside
`--model`. Framework roles accept the same pair in config. `_provider-exec` is an
internal raw execution helper; it never exposes a raw-key read command.
Provider outputs use `airship schema providers`. Model roster entries add optional
`provider` and `provider_name`, with sources `provider`, `manual` and `fetched`.
Units, resolved settings and history carry optional `provider` ids.

`provider_not_found` means configure metadata; `provider_key_missing` means run
`providers key ID --stdin --host H`. `provider_unsupported` means choose a capable
runtime/wire API. `provider_unavailable` covers an incompatible destination endpoint
or failed launcher execution. `provider_secret_unavailable` means unlock/fix the
host's credential store. `provider_request_failed` gives a generic request failure;
response bodies and credential-store diagnostics are never returned.

The internal provider executor validates the unit identity and launch id, exact saved runtime argv and provider before reading a key. Runner steps additionally name an unfinished saved exec key. Arbitrary commands, another provider, stale launches and completed steps are refused. Provider key dry runs never consume or forward stdin.

Native runtime login checks execute in a bounded scratch pane on the running managed tmux server, preserving
its service bootstrap and environment (including native credential-store access). A managed
server is required; probes never start a server or fall back to the calling shell. Failure in a running server's
context yields unknown, without shell fallback. Doctor's `runtime.<name>.login` check always probes
fresh in the same context. Explicit sign-in starts a new authentication even if an earlier check
reported signed in; an already active attempt remains idempotent. The sign-in worker uses the
managed context too, in a service-owned scratch pane without logging native authentication output.

Transcript notices use human lifecycle labels. Empty Claude stop-hook summaries are omitted;
human hook reasons remain. Compaction, local commands, session starts, API errors and Codex
interruption/error/warning events never fall back to internal subtype names.

## 13. Unit commands and skills

`airship unit-commands <target> [--refresh] --json` reads the unit's runtime and working directory
on its host, using normal target resolution and forwarding. It leaves `airship commands --json`
(the CLI catalog) unchanged. No user prompt or inference turn is issued by discovery.

Output schema: `airship schema unit-commands`. Data contains `unit`, `host`, `runtime`, `cwd`,
`commands`, `mid_message` and optional `discovery`. Each command has:

| Field | Meaning |
|---|---|
| `name` | Completion name, without the leading slash |
| `description` | One-line display description |
| `argument_hint` | Argument placeholder; empty when unavailable |
| `source` | `built-in`, `user`, `project`, `plugin` or `prompt`; system skills use `built-in` |
| `group` | `builtin`, `skill` or `custom` |
| `behavior` | `send`, `terminal` or `unsupported` |
| `invocation` | Native text to send, without arguments; usually `/name`, `$name` for Codex skills |

Clients complete `/name ` in the composer, preserve the argument suffix verbatim, and replace
only the command prefix with `invocation` before using `send --text`. Interactive `terminal`
commands open Terminal and use `send --draft --text` through the same ready gate. The user presses Return in Terminal; discovery and completion never submit interactive picker choices. Unsupported commands are
shown disabled. Non-interactive built-ins such as `compact` (and Codex `review`) use `send`, so Chat submits them directly; a draft left in a native input would block later queued sends. Current adapters report `mid_message: false`: slash dispatch begins a message.
A literal slash later in prose is left alone.

The host caches successful discovery for 30 seconds per runtime and cwd. A changed runtime or
cwd uses a different key immediately; `--refresh` bypasses the cache. Failures produce the normal
error envelope with a hint, never a successful empty list. Units with no runtime return an empty
list. Missing runtimes use `runtime_not_installed`; failed control exchanges use `timeout`.

Claude Code uses a metadata-only SDK initialize request with hooks disabled and session persistence
disabled. Native command visibility wins; bounded local frontmatter annotates user/project sources.
Known local TUI commands supplement older SDKs. Codex uses `skills/list` and `config/read` without
starting a thread. Its TUI built-ins use an adapter-owned presentation catalog because app-server
has no slash-command listing API. Skills use native scope, plugin and enabled metadata; legacy
user prompt metadata is shown only for older TUI versions. Runtime-local configuration may enable
session-only features that a fresh metadata probe cannot observe; Terminal always provides the
unit's authoritative interactive menu.

## 14. Message attachments

`send UNIT --text T --attach PATH [--attach PATH ...] [--queue]` attaches local files.
`--file` continues to mean message text; it never uploads an attachment. An attachment-only
message uses `--text ''`. `--attach-range PATH:START:END` requests an inclusive positive text
line range; it may repeat. The composer exposes this through a file chip. Image/PDF ranges
are refused. The path may contain colons; the last two components are the range.

The invoking CLI resolves local attachment paths; the local service validates their contents.
Remote sends with `--attach` or `--attach-range`, including dry runs, refuse with
`attachment_upload_failed` before forwarding, file inspection or queue acceptance. The destination
also refuses these flags on authenticated delegated requests. Keep the original draft and use
`upload` followed by a verified destination descriptor through `--attachment`; automatic local-file
staging during remote Send is unavailable. An absolute path never establishes origin-file ownership.
`upload` returns destination `host`, `dir` and `paths`, not attachment descriptors. Build a descriptor
from the retained source name, byte size, kind and SHA-256, substitute the returned destination host
and corresponding path, and preserve any line range. The destination revalidates host, contents and
range before accepting Send; a wrong host or changed digest refuses without queue acceptance.
Explicit upload gathers source paths and copies files into a private archive, comparing each
opened file's dev/inode/size/mtime/ctime before and after copying. Local attachment inspection
resolves supported selection symlinks once, opens the
resolved file without following a replacement final symlink, checks the open descriptor's regular
type and dev/inode/size/mtime/ctime before and after reading, and hashes the same bytes it retains.
Local pending descriptors retain the original absolute file path. `--attachment JSON`
accepts an already staged descriptor on the unit host; host validation is still mandatory.
A forwarded invocation refuses unstaged `--attach` paths. No directory, device or socket is
accepted; top-level file symlinks follow the existing upload behavior. Limits apply equally
to local and remote targets: 10 attachments, 20 MiB per file, 50 MiB per message. Text/source
files, PDF, PNG, JPEG, GIF and WebP are accepted; unknown binary formats and mismatched image
headers are refused. Files with no extension must be UTF-8 text. A remote upload uses existing
seven-day upload retention; local originals must remain available until delivery.

Adapters advertise `RuntimeCaps.file_references` and `image_references` (default false), also
exposed as `unit.attachment_support:{files,images,delivery,max_file_bytes,max_total_bytes,max_count}`.
The current adapters deliver `host_reference` context through the same claim/ready gate and
native text send: Claude Code requests Read on the host path; Codex requests its local-image
tool for images. Tool/model permissions remain authoritative. This does not imply direct image
input or guaranteed eager image loading. Startup-only image flags are not injected into a live
TUI. No runtime restart, clipboard operation, direct API turn or permission change is performed.

`send.data.attachments[]` and queue messages carry `{name,host_path,size,kind,host,delivery,sha256,
line_start?,line_end?}`. `kind` is `file|image`, sizes are bytes, delivery is `host_reference`.
The host validates type, size and SHA-256 again immediately before input. During that check it
retains the inspected bytes and creates a private snapshot for native file tools to read later,
so replacing or editing the source after validation cannot change the delivered context. These
snapshots use the existing seven-day upload retention, 0700 directories and read-only files.
Send results and pending queue descriptors identify the source; native references and transcript
receipts identify the delivery snapshot. Descriptor fields and schemas are unchanged.
Edits/reorders preserve attachment descriptors. A missing/changed queued file keeps its pending row with `error` metadata
and never touches the pane; cancel it and reattach to send a replacement. Unconfirmed submission
retains the existing unknown-delivery behavior. Dry run validates local inputs, capabilities and
the ready gate without uploading or writing; remote dry runs require already staged destination descriptors.

The host retains at most 200 session-scoped attachment receipts. Transcript reads/follow join
only an exact native user message and replace its generated reference suffix with the original
message plus optional `attachments[]`. No optimistic feed row is created. Native messages outside
this bounded receipt window retain their ordinary text references. Schemas: `send`, `queue`,
`transcript`, `unit` and `status`.

Errors: usage `attachment_source_missing`, `attachment_type_unsupported`,
`attachment_range_invalid`, `attachment_changed`; refused `attachment_too_large`,
`attachment_upload_failed`, `attachments_unsupported`, `attachment_images_unsupported`.
Every failure retains a hint; the app keeps draft text/files and a copyable attempted command.


### Plain login shell

`attach UNIT --shell` opens the host user's login shell (`-l`) in the managed unit's
recorded working directory. Remote targets use the ordinary `ssh -t` attach route.
It creates no tmux session and sends no input to the agent. It works for stopped units
whose directory still exists. Pane references and `--nest` are refused with
`invalid_value`; unavailable directories use the same error with a recovery hint.
The shell environment removes tmux and managed-caller identity. No TTY still yields
`no_tty`. `--dry-run` returns `{argv, env, cwd}` without changing directories or spawning
a shell; `env` lists removed keys as null. Ordinary attach remains unchanged.

### Native move wait diagnostics

Source move records and ls/status move objects expose optional wait_reason from each committed
waiting pass; text ls shows `moving → D (waiting: <reason>)`. Clear the reason on phase advance.
Current-turn working/idle observations remain recorded under a move lease without triggering
input/restart/handoff. Native speed, pre-copy, fail-fast export and context-fit contracts are
moves.md §12.6 and Gate 3 G3-MOVE-SPEED, not claimed legacy-reference performance.

### Retained-session index lifecycle

Native session ownership is retained transactionally for every observed unit/launch/session
binding, including session replacement within a launch. Historical references carry the recorded
runtime configuration and working directory; discovery never establishes ownership. Forgetting
closed history removes that launch's retained ownership, prevents reimport from its closed unit
row, and invalidates derived cursors when the last owner of a native session is removed.

The service's derived `state/transcripts.sqlite3` uses private permissions and immutable event
versions. Search and historical transcript cursors expire after fifteen minutes; at most 32
snapshots and 128 cursor positions are retained. Expired, evicted or rebuilt-index cursors return
`invalid_value`. A new query observes transcript replacements while existing snapshot pages keep
their original event versions and ownership labels. Native byte offsets and chronological event
positions are distinct, so multiple events emitted from one JSONL record page independently.
Adapter continuation retains at most 128 pending tool calls and 4 MiB of tool context; exceeding
adapter context bounds produces a coverage warning. It never launches a runtime to repair history.

Native deployment resolves `airship-<platform>` (or the macOS universal artifact) with an exact,
unique `SHA256SUMS` entry in the home `artifacts` directory, beside the executable, or in the
source target release layout. A matching running native executable may supply local build bytes
when no staged release/checksum inventory exists; its retained bytes are SHA-256 hashed and the
remote copy verifies that same digest before publication. Platform headers are checked before use.
A matching installed binary is reused. An enrolled native installation can upgrade through the
tracked host service manager while preserving active move records, after unfinished or uncertain
non-move operations are resolved. Deployment stages and verifies the replacement before stopping the service, preserves
units, swaps the binary atomically, and verifies the restarted service and enrolled channel.
Verification failure restores the previous binary and restarts the previous service; an
unconfirmed restoration retains an unknown operation outcome. Host deployment fans out
sequentially with the controller last; its invoking native CLI completes the controller restart
handoff. Native release versions may differ when the public schema major and private handshake
remain compatible. Legacy installations are refused with remedy `airship migrate check`; native
deployment never performs legacy cutover. Deployment records intent before copying, preserves the
original bootstrap payload for explicit retries, pins the returned target identity and applies the
current settings/framework publication through authenticated `_host apply`. Failed transfers retain
unknown operation outcome and are never automatically replayed.

Configuration push and host permission mutations retain the stale host list and include each
host's error in details.hosts and in the error message. A completed binary deployment whose
permission publication is blocked by a move reports config_pending:true and config_error; its
publication stays pending for automatic retry after the move clears.

A rolled-back or cancelled move result targets the source host and original unit name, and reports
the original native session ID. It does not direct recovery attachment to an aborted destination.

## Work-only recovery checkpoints

All checkpoint commands require a verified operator and `--operator`, except the private export
command which requires the same verified authority through the authenticated bridge.

| Command | Arguments | Result |
|---|---|---|
| `checkpoint ls` | optional `--host HOST` | Local retained receipt summaries in `checkpoints[]` |
| `checkpoint capture TARGET` | local unit name or immutable unit ID | Captured work-only checkpoint summary |
| `checkpoint sync SOURCE` | another enrolled source host | Newly verified peer copies in `checkpoints[]` |
| `checkpoint restore ID DESTINATION` | retained ID and absolute fresh destination | Summary and destination, without starting a runtime |

Each summary contains `id`, `source`, `unit`, `unit_id`, `launch_id`, `session_id`, `runtime`,
`captured_at` (Unix seconds), `age_seconds`, `bytes`, `work_only: true` and `limitation`.
These are work snapshots, not exact runtime-resume checkpoints or evidence that the source stopped.
The `checkpoint` schema owns public results. Private `_checkpoint export ID [--file INDEX
--offset BYTES]` returns a bounded receipt or at most 32 KiB of one artifact; normal public
commands never output workspace contents. Existing errors express failures: `unit_not_found`,
`host_not_found`, `operator_only`, `caller_unverified`, `invalid_value`, `content_too_large`,
`busy`, `unreachable` and bridge authorization/version errors. Existing work is never overwritten.
Defaults, exclusions, limits, retention and consistency are owned by service.md's checkpoint section.
