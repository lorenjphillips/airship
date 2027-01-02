# airship wire protocol, v1

This is the contract between the `airship` CLI and everything that reads its output: the macOS
app, the Claude plugin, scripts and other agents. It covers the envelope, event lines, exit codes
and `error.code` strings, caller identity as it shows in output, the shape of each read command's
`data`, and the compatibility rules.

The machine-readable form of every shape is a JSON Schema (draft 2020-12) shipped in the CLI:

```sh
airship schema                 # list the schema names
airship schema status --raw    # one schema document, no envelope
airship commands --json        # every command: flags, effects, agent_safe, output schema, exits
```

Schema id: `airship/v1`. Discover command arguments in the generated [CLI reference](cli.md) and exact output shapes with `airship schema`.

---

## 1. Calling the CLI

- One native executable `airship` (`~/.airship/bin/airship`), with local host service and authenticated SSH delegation.
- `--json`, or `AIRSHIP_JSON=1` in the environment, selects JSON mode.
- **Nothing prompts.** No command reads stdin unless a flag says so (`send --stdin`,
  `send --file -`, `transcript --follow`). `attach` is the only interactive command.
- `AIRSHIP_CLIENT=app` marks calls made by the app (recorded in audit and `answered_by`).
- Global flags on every command: `--json`, `--host ID|auto|all`, `--dry-run` (write commands
  only; read commands reject it), `-q/--quiet`, `-v/--verbose`.
- A dry run validates and plans, and changes no configuration, unit, decision, queue or
  credential. It may refresh read caches and record the read-only checks it ran. Write
  commands that cannot plan, such as `accounts add`, `checkpoint capture` and the internal
  `_move` steps, reject the flag.

For `lane`, put role flags after the role and any reference. A bare flag means
true. The next word supplies its value if it does not start with a dash. Use
`--FLAG=VALUE` for values starting with a dash. Give each role flag once.
For example, `airship lane build 7 --draft` requests a draft PR, and
`airship lane gate --prs 12,13` gates the merge of both PRs.

In a service invocation, `arguments.flags` maps names without leading dashes
to values, as in `{"role":"gate","flags":{"prs":["12","13"]}}`. The target
host checks its active role declaration before running the resolver. A `bool`
accepts a boolean or the string `true` or `false`. A `text` value stays a
string. A `list` accepts an array of strings or comma-separated text with
items trimmed in both forms. Empty or whitespace-only items are invalid.
The resolver and runner receive the typed values and declared
defaults alongside the existing launch arguments in `flags`. Catalog options
keep their normal meaning. Unknown options and invalid role flag values return
`bad_args` (exit 2) naming the option.

Each role declares its flags as an array of objects with a unique `name` and
a `type` of `bool`, `text` or `list`. Names match `^[a-z][a-z0-9-]{0,31}$`
and cannot reuse lane arguments or global options. A `default` must be a JSON
boolean, string or array of nonempty strings matching the declared type.
A missing or null default leaves the flag absent. Invalid declarations return
`framework_invalid` identifying the role and flag.

For `lane` and `lane run`, remote placement sends the caller's working directory
as `~/relative/path` when it falls under either the configured account home or
the physical path of that home. The selected host expands it against
its own account home. Absolute paths outside the caller's home stay unchanged.
Use `--cwd` to override the directory. Absolute overrides are literal, relative
overrides start at the mapped caller directory, and quoted paths such as
`--cwd '~/project'` use the selected host's home.

## 2. Output streams

| Mode | stdout | stderr |
|---|---|---|
| JSON | exactly one envelope (§3), preceded by event lines (§4) for streaming commands | human progress, warnings, errors |
| text (default) | human rendering of `data` | warnings and errors |

Text output for `lane <role>` is one line with `host:name`, role and reference; JSON retains the full launch record.

Text output is not a contract. `2>/dev/null` always leaves clean JSON on stdout.

## 3. The envelope

Success:

```json
{"schema":"airship/v1","ok":true,"command":"start","host":"box-a",
 "data":{"unit":{"id":"box-a:planner","name":"planner"}},
 "warnings":[{"code":"model_unverified","message":"<model> is not in the codex roster on box-a","hint":"airship models ls --host box-a --refresh"}]}
```

Failure:

```json
{"schema":"airship/v1","ok":false,"command":"send","host":"box-a",
 "error":{"kind":"not_ready","code":"draft_in_input","message":"planner has unsent text in its input box",
          "hint":"retry later, or pass --queue to deliver at its next ready point","details":{"unit":"box-a:planner"}},
 "data":null,"warnings":[]}
```

| Field | Rule |
|---|---|
| `schema` | Always `airship/v1` in this major version. |
| `ok` | `true` exactly when the exit code is 0. |
| `command` | The catalog path joined by spaces (`"move check"`, `"host set"`). |
| `host` | The host that executed the command (the invoking host for fan-out and controller commands). |
| `data` | The result. On failure `null`, except useful results: exit 8, doctor reports (exit 6 `requirement_missing`), framework validation reports (exit 14 `framework_checks_failed`), wait timeouts (exit 5 `timeout` / `not_answered`), move outcomes (exits 10–13). |
| `error` | Only when `ok` is false: `{kind, code, message, hint, details}`. `kind` maps 1:1 to the exit code; `code` is the specific string; `hint` is one copyable next step or `null`. |
| `warnings` | Always present: `[{code, message, hint}]`. Warnings never change the exit code. |

Schema: `airship schema envelope`.

Fan-out retains useful `data` from answered failures. `doctor --host all` merges every
answered report, prefixes check ids and titles with the host, and uses the worst check
verdict. Failed checks exit 6 `requirement_missing`; only hosts that could not be checked
cause exit 8 `partial`. `error.details.unreachable` lists transport failures only;
`error.details.hosts` retains the original errors for hosts without a report. Framework
validation follows the same rule, with exit 14 `framework_checks_failed` for answered fails.
`host check` still returns reports with exit 0 even for failed checks. A named host without
a report retains its original error (including exit 6 `version_skew`); `host check --all`
retains that error alongside a synthetic failed check.

Status distinguishes an unreachable host (`reachable:false`) from an answered collection
error (`reachable:true`, non-null `error`). Returned partial fields and original errors are
retained; `status` and `ls` exit 8 if collection could not finish. `host_error` watch events
retain the original error kind; only `unreachable` denotes a transport failure.

### 3.1 Commands outside the envelope

| Command | Output |
|---|---|
| `hook <runtime> <event>` | The runtime's native hook JSON, or nothing. Lifecycle hooks always exit 0. Internal `StatusLine` forwards the configured user command's stdout, stderr and exit status after collecting a sanitized local usage snapshot. |
| `attach` | Attaches through the native supervisor, tmux or `ssh -t`. Errors before the exec use the envelope. `attach --dry-run` returns `{argv, env}` in an envelope. `attach UNIT --shell` opens a plain login shell on the unit host; its dry run adds `cwd` and lists removed environment keys as null. |
| `_move send` | A raw tar stream; errors on stderr. |
| `_stub-tui` | The test runtime's screen. |
| `schema <name> --raw` | The bare schema document. |

For `AIRSHIP_CLIENT=app`, the embedded terminal routes uncaptured wheel events to
local scrollback. Programs that request mouse reporting receive wheel events at the
pointer position. Shift keeps scrolling local. An alternate screen without history
ignores uncaptured wheel events so they cannot recall prompts.

An app attach enables tmux mouse handling for copy mode only in the target session.
When the last client leaves, the session returns to its prior mouse setting, including
an explicit override or inheritance from the global setting.

The native supervisor keeps the app on the primary screen. Each attachment
tracks its own position in the supervisor's bounded history. Snapshots put newly
scrolled rows into local scrollback as plain text before repainting the formatted
viewport. The replay positions the cursor at the receiving terminal's bottom row.
Only primary-screen scrolling advances history, including rows scrolled immediately
after returning from the alternate screen. Wrapped lines and explicit scroll
commands count even when the history buffer is full. The count is independent
of where reads split a screen switch or a line. Resizing or reconnecting another
client does not consume those rows.

The optional supervisor accepts up to four read-only screen streams per PTY.
Each attach checks the launch receipt and opens a private socket. The supervisor
checks the peer UID and launch token before moving a viewer out of the eight
request slots. A stream carries one initial snapshot, then wakes on output or
resize. One second of inactivity produces an empty heartbeat so the client can
check its size if it missed a window signal. Older supervisors and additional
viewers use one-shot snapshots with a 30 ms idle interval. Input and window
signals wake the client on both paths. A screen offset tracks the revision of
the viewport, so another viewer's resize invalidates even an idle snapshot.
Raw replay offsets still count PTY bytes.

Input uses a fresh authenticated request for each chunk. If an input or resize
request fails, the client stops sending requests and never retries the input.
It allows up to 250 ms for pending streamed frames, including time spent
writing them to the terminal, then returns the original error. Reattaching
starts a new authentication and snapshot exchange.

The PTY resize and parser size change share the output parser's lock. A failed
resize leaves the parser unchanged. The supervisor writes snapshots outside
that lock and tracks each viewer's history independently. It marks the last
frame complete only after both child exit and PTY drain. The supervisor
removes the launch receipt before acknowledging close. It stops listening
before giving existing streams up to five seconds to finish, so a stalled
viewer cannot delay a replacement launch.

## 4. Event lines (streaming commands)

`move`, `evacuate`, `status --watch`, `tour`, `adopt --wait`, `wait`, `move wait` and `transcript --follow` print one
event line per step in JSON mode, then the final envelope. A line without `ok` is an event; the
line with `ok` is final and always last.

```json
{"schema":"airship/v1","command":"move","host":"studio","event":{"ts":1792000041,"type":"phase","phase":"transfer","host":"box-a","msg":"1.8 MB"}}
```

- `type` ∈ `phase log check host host_beat host_error unit waiting transcript transcript_reset`.
- Move `phase` ∈ `preflight reserve quiesce freeze snapshot transfer prepare fence start verify go release finalize`.
- `status --watch` never ends on its own. Per host it sends `host` (a full `status.hosts[]`
  object on first read, change, refresh or reconnect), `host_beat` (nothing changed) or
  `host_error` (`{code, message, hint}`). Writing a line `refresh` to its stdin forces a full
  frame from every host. EOF on stdin is ignored. A watcher that reads too slowly or stops reading is
  disconnected from the service; the CLI reconnects and prints a full `host` frame, never the frames
  it missed. A connection lost before its first frame ends the watch with `service_unavailable`.

Schema: `airship schema event`.

## 5. Exit codes

| Exit | `error.kind` | Meaning | Retry? |
|---|---|---|---|
| 0 | — | ok | — |
| 1 | `internal` | bug or unexpected environment failure (`details.log` has the log path); `not_implemented` while a command is being built | no |
| 2 | `usage` | bad flags or values, missing confirmation phrase, invalid effort or ctx limit, field too long, no TTY for `attach` | fix the call |
| 3 | `no_capacity` | no host can take the unit; `details.hosts` gives a reason per host; nothing changed | later |
| 4 | `not_found` | unit, host, pane, decision, move, history id, role or tier does not exist | no |
| 5 | `not_ready` | busy, dialog, draft, not running, not submitted, leased by a move, decision moving, wait timeout; unconfirmed dialog input requires inspection | **yes** |
| 6 | `refused` | policy said no (operator-only, lane asking, ask cap, answer forgery, unmanaged pane, permissions, preflight fail, version skew) | after the remedy |
| 7 | `unreachable` | service/host unavailable, or accepted operation outcome unknown | inspect accepted operation; never blindly retry input |
| 8 | `partial` | fan-out or multi-target with mixed results; `data` holds what succeeded | the failed part |
| 9 | `ambiguous` | a target matched several units or hosts; `details.matches` | qualify it |
| 10 | `rolled_back` | move failed before commit; unit runs on the source, work intact | per `details.cause` |
| 11 | `frozen` | move stopped with the unit running nowhere; work intact on the source | `airship move resume <id>` |
| 12 | `release_pending` | move committed; source cleanup unfinished; never roll back | `airship move resume <id>` |
| 13 | `in_progress` | a move is still running (or another driver holds its lease) | `airship move wait <id>` |
| 14 | `framework` | the configured framework is broken and the command needs it, a framework hook failed, or `framework validate` found failures | fix the framework |

Every `error.code` belongs to exactly one kind. The registry (`airship schema error-codes`,
fields `x-exit`, `x-codes`, `x-warnings`):

| Kind | Codes |
|---|---|
| `usage` | `bad_args` `confirmation_required` `operator_flag_required` `as_required` `invalid_effort` `invalid_ctx_limit` `invalid_name` `invalid_ref` `reserved_name` `field_too_long` `no_tty` `unknown_key` `invalid_value` `role_requires_reparent` `stub_disabled` `config_invalid` `config_version` `upload_source_missing` `invalid_provider` |
| `not_found` | `unit_not_found` `host_not_found` `pane_not_found` `decision_not_found` `move_not_found` `history_not_found` `role_not_found` `tier_not_found` `runtime_not_installed` `provider_not_found` |
| `not_ready` | `busy` `dialog_open` `draft_in_input` `not_running` `not_submitted` `starting` `refreshing` `unit_moving` `decision_moving` `idle_timeout` `blocked_wait` `move_cancelled` `dialog_changed`, `dialog_closed`, `dialog_unconfirmed`, `dialog_unanswerable` `timeout` `not_answered` `sign_in_changed` `sign_out_unconfirmed` `decision_delivery_unknown` `decision_not_unknown` |
| `refused` | `operator_only` `lane_cannot_ask` `lane_cannot_receive` `ask_cap` `ask_cap_host` `answer_forgery` `outbox_full` `not_managed` `not_adoptable` `permissions_exceed_host` `needs_unattended` `requirement_missing` `role_refused` `role_not_accepted` `preflight_failed` `single_host` `past_freeze` `nested_attach` `protected_key` `not_controller` `version_skew` `runtime_logged_out` `exec_outside_runner` `already_exists` `already_answered` `no_refresh_cap` `host_has_units` `units_running` `upload_too_large` `sign_in_unsupported` `sign_out_failed` `provider_unsupported` `provider_key_missing` `provider_secret_unavailable` `provider_in_use` `provider_request_failed` `provider_unavailable` `mobile_unauthorized` `mobile_request_refused` `mobile_token_invalid` |
| `no_capacity` | `no_capacity` |
| `unreachable` | `unreachable` `mobile_outcome_unknown` |
| `partial` | `partial` `stale_hosts` |
| `ambiguous` | `ambiguous` |
| `rolled_back` | `move_rolled_back` |
| `frozen` | `move_frozen` |
| `release_pending` | `move_release_pending` |
| `in_progress` | `move_in_progress` `move_lease_held` |
| `framework` | `framework_missing` `framework_invalid` `framework_incompatible` `framework_hook_failed` `framework_checks_failed` |
| `internal` | `internal` `not_implemented` |

Warning codes: `framework_missing` `framework_invalid` `framework_incompatible`
`framework_changed` `repo_overlay_unpinned` `model_unverified` `effort_clamped`
`permissions_degraded` `hooks_unavailable` `session_missing` `adoption_remain_on_exit` `adoption_wrapper` `policy_stale` `config_stale` `as_ignored` `unknown_config_key`.

Exit codes are stable within `airship/v1`. New conditions get new codes, never new meanings for
an existing exit.

Capacity objects include optional `occupants` with `units_by_role` (named live units
with origin and in-place status) and active `reservations`. `no_capacity`
error details include `hosts` reasons and `capacity` objects keyed by host; a local
rejection also includes `host`. Dry-run slot preflight `detail` includes `host` and
`capacity`. Explicit-host placement reports only the requested destination.

## 6. Callers and authority

`airship whoami` reports how the CLI sees its caller (schema `whoami`):

```json
{"caller":{"kind":"unit","unit":"planner","host":"box-a","role":"orchestrator","source":"pane","pane":"%3","server":"airship","client":"cli"},
 "caps":{"refresh":true,"inbox":true,"restart":true,"oneshot":false},
 "may":{"ask":true,"ask_as":false,"answer":false,"start":true,"send":true,"move":true,"change_permissions":false},
 "host":{"id":"box-a","permissions":{"mode":"ask","label":"Asks first"}},
 "framework":{"identity":"default@1.0.0+3c9e…","warnings":[]},
 "guide":"airship guide --for orchestrator"}
```

- `caller.kind` remains `unit|external`; additive `verified:true|false` records service provenance. A unit is identified by kernel peer/process/start evidence and managed/adopted ancestry; hints are not authority. Unverified external-kind callers have `may.answer:false` and cannot change permissions.
- `source` remains `pane ancestry env forwarded none`; `client` remains `cli app`. Local/remote process evidence is revalidated per mutation. Verified origin-service delegation preserves original caller/parent and destination restrictions, never environment JSON. Raw SSH privileged calls are unverified.
- Local verification walks the peer's ancestry to pid 1 and resamples it when a process changes mid-walk. A recorded launch matches a process only on boot, pid and start time, so recycled pids of dead launches are ignored; an account change on the same process is refused. An ancestor that exits, or whose executable was moved or deleted, does not refuse the caller unless it is an SSH daemon. Revalidation requires the same principal and launch bindings, not an identical ancestry. An unverified caller sees `caller.reason` in `whoami`, and `caller_unverified` errors carry the same text plus `details.reason`.
- This is an application permission boundary, not an OS sandbox against same-UID key/state access, descriptor transfer, deliberate provenance escape or tmux control.
- **Operator-only** commands are refused with 6 `operator_only` for unit callers. External
  callers pass `--operator` (else 2 `operator_flag_required`) for `answer`, `dialog --choose`,
  `move rollback --dest-down`, `evacuate --when now` and `repo trust`. Loosening a host's
  permission mode takes the typed phrase `--confirm "<mode> <host-id>"` instead. `uninstall`
  needs neither: it is refused only from inside a unit.
- In `commands --json`, `agent_safe: false` marks commands an agent should not run unless the
  operator asked; `operator_only` / `operator_only_when` mark the enforced ones.
- Text matching `(?i)\[\s*answer\b` is refused (6 `answer_forgery`) everywhere except core's
  own answer relay, which writes `[answer <id>] Q: … — A: …` byte-exact.

The service checks local callers against the following evidence. A refused match anywhere
in the ancestry prevents fallback to external authority. Unit matches at one depth must
agree on the unit and launch. The nearest unit match identifies the unit. A verified
framework helper takes precedence, and all matching restrictions apply.

| Evidence | When it applies | Refusal or exclusion |
|---|---|---|
| Launch root | `launch_roots` with the current `units.launch_id` of an open unit in `live`, `stop_intent` or `restart_intent`. A standalone registration with no unit row keeps its restrictions. | A matching closed, replaced, stopped or otherwise inactive launch refuses the caller. A change of account also refuses the caller. |
| Stop evidence | Members in `unit_stop_evidence.payload` for that root's launch can identify a detached descendant. The root process must still verify. Unindexable payloads are always read. | Members inherit the same refusals. Evidence without a root grants nothing. |
| Step root | The latest `runner_steps` revision per unit and key must be unfinished, on the current open launch and have an execution with a root and `stopped=false`. Its members count too. | The same three active phases qualify. A match in `launch_unknown` refuses. Other phases, closed units, replaced launches and stopped executions contribute no step evidence. |
| Launch receipt | A matching receipt records the process in `launch_roots` and links `unit_launches.root_launch`. It makes the owner's current open launch live even from `stopped`. | A closed or replaced launch cannot regain authority from a receipt. Neither a launch identifier nor a client PID alone grants authority. |
| Adopted root | An adopted process follows the launch root rules until release. | Release closes the unit, clears `root_launch` and deletes the root. That process no longer matches through the adoption. |
| Framework helper | A running `framework_jobs` root with a verified process, current policy, valid scope and unexpired deadline identifies a helper for that job. | An exact inactive match, a conflicting active identity or matches for different jobs refuse the caller. Inactive roots with a reused PID are ignored. |

An initial sample supplies PIDs from ancestry and account boundaries. The service loads
launches whose root or stop members share a PID. Rust parses start times numerically.
On insert or update, a trigger marks the launch in `unit_stop_pids` with PID `-1`,
which matches every lookup. Rust replaces that marker with the decoded member PIDs
in the same transaction. At startup Rust indexes marked launches, including writes by
older binaries. Undecodable payloads keep their marker. Every lookup includes NULL
launch keys and root PIDs that SQLite did not store as integers in the `u32` range.
At an account boundary, a matching boot and PID suffice for refusal if the start is unreadable.
Offline admission checks direct launch roots and framework helpers. Later local install and
uninstall checks fetch direct roots again. Every classification uses fresh ancestry after
the reads. A missing or replaced peer immediately gives `PeerUnavailable`.

The 10,000-row and byte limits apply to one caller's candidates. Damaged records fail
verification only when selected by PID or unindexable. A new PID triggers another lookup
for the union of PIDs. A third lookup that still misses a PID refuses the caller.
Snapshots and launch admission still read all units (issue 591).

## 7. Shared objects

All fields are optional to readers; clients must tolerate missing and unknown fields. Times are
Unix seconds (int, or fractional seconds for transcript events); sizes are bytes unless the key ends in `_mb`/`_gb`.

`host.tmux.server.services_pending` is an optional boolean. True means a scheduler
backend change or legacy service-label migration was deferred to preserve the running
managed server. Retry `airship init` on that host after its server stops naturally.
It is distinct from `rehost_pending`, which tracks the tmux service definition or owner.
Ordinary tick schedule updates apply under the per-host tick lock while units run.
Worker `--host all` reads and watches omit a controller with no configured SSH alias;
that controller remains in the inventory. A configured alias that fails is still an error.

**unit** (schema `unit`)

```json
{"id":"box-a:planner","name":"planner","host":"box-a","role":"orchestrator",
 "caps":{"refresh":true,"inbox":true,"restart":true,"oneshot":false},
 "runtime":"claude","server":"airship","socket":"/tmp/tmux-1000/airship","target":"planner:0","pane_id":"%3",
 "origin":"launched","activity":"working","reason":"running tests","since":1792000000,
 "blocked":null,"last_message":"Opened PR for the login fix.",
 "session_id":"5b7e…","model":"<model>","model_source":"config:models.claude.orchestrator","model_warning":null,
 "effort":"high","tier":"balanced",
 "ctx_tokens":182000,"ctx_window":1000000,"window_source":"observed","ctx_limit":700000,"ctx_limit_source":"derived:70%",
 "permissions":{"mode":"ask","read_only":false,"source":"host","matches_host":true,"exceeds_host":false,"pending":null,"degraded":null},
 "pending":null,"auto":true,"parent":null,"owner":"operator","dir":"/home/you/.airship/worktrees/app/planner","started":1791990000,
 "tags":{},"framework":{"chips":[{"text":"3 merged/2h","tone":"ok"}],"data":{}},"result":null,
 "caps_reason":null,"refresh":{"phase":"","cooldown_until":null},
 "move":null,"moved_from":null,"moved_at":null,"move_notes":[]}
```

- Configuration `model: null` inherits the next non-null value in config.md §7.2. A resolved unit `model: null` means no model flag is passed.
- `parent` is the caller’s stable `unit_id` for local `start` and `lane` launches,
  `origin-host:unit_id` for remote placement, or null for external operator launches.
  Framework resolvers cannot override it. `exec` steps retain their existing runner and its parent.
- Use `--set launch.codex_app_server=false` for `codex exec`, or
  `--set launch.codex_app_server=true` on a fresh lane to
  require the local App Server over stdio. It refuses interactive approvals,
  write access with auto approvals and step replay. Interactive sessions are unchanged.
- The default framework uses `null` to enable automatic selection only
  for fresh native read-only Codex turns. Bounded probes must report exactly
  `codex-cli 0.177.3` and document stdio as the default for `--listen <URL>`.
  Otherwise Airship uses `codex exec` with the same read-only sandbox and
  approval policy `never`. There is no fallback after an App Server launch.
  For an installed runtime, `doctor` reports this automatic fallback as a warning
  with the host in the title and the detected version in `detail`. The check ID
  is `runtime.codex.exec.unsupported_version`, `runtime.codex.exec.help_changed`
  or `runtime.codex.exec.help_unavailable`. Mesh reports prefix remote checks
  with the route. A new version requires fresh, recovery and continuation
  evidence before it joins the adapter's accepted list.
- The runner step retains its mode across host moves. For App Server recovery,
  the first two acknowledgements within 4 KiB of stdout must identify the bound
  thread and a valid turn. Moves and subsequent readers keep that pair without
  carrying process details. Live and saved output must complete that exact turn.
  Missing or conflicting evidence blocks recovery. An unsuccessful App Server
  step or a Codex step with unknown mode cannot be retried with `--again`.
- On review resume, `exec --recover-only LAUNCH` requires the saved App Server
  attempt for that original launch, unit and key. It may return a verified result, follow the active execution or use
  `thread/read` for the recorded thread and turn. It must never create an intent,
  send a prompt, start a turn or fall back to `exec`. A checkpoint without an
  original launch or with uncertain publication still requires inspection.
  Deliberate continuation is separate and requires a settled thread.
- Built-in runners hold an exclusive per-unit lock from checkpoint loading through
  result publication. Overlapping runs fail immediately. On every return the runner
  explicitly releases the lock so a resume can start even if a child process still
  holds a copy of the file descriptor.
- Built-in runners bind `runner.json` to the stable unit ID. A fresh lane starts
  with empty checkpoints. Resuming with mismatched or unscoped checkpoints fails
  safely and preserves them for inspection. The runner sends its ID to `_finish`
  even after a rename. This records a separate launch receipt and leaves interrupted
  steps recoverable. Gate tails retain at most 40 lines and 16 KiB. Serialized results
  over 512 KiB fall back to a summary marked `truncated`, leaving room for the receipt.
- A service restart does not end a lane. A runner's `exec`, `_rehydrate`, `_finish` and `repo ls`
  calls wait up to 10 minutes for the service to return, then rejoin the same step. The turn keeps
  running in its own terminal window meanwhile. After a request that may have been delivered, the
  retry drops `--again`, so a turn is never started twice. If the service stays away longer, the
  runner records its launch in `interrupted` in the unit directory and exits. After the service
  starts, it restarts that lane at once from its checkpoint and native
  session. These restarts count toward `tick.max_restarts`, and stopping the lane cancels them. A
  turn that had already ended is read from its saved output, not run again. If the runner had
  already written its own `result.json`, the tick records that completion and does not restart the
  lane. One exception fails the gate: a framework's own `move.rehydrate` hook that was running when
  the service stopped is never replayed, because its outcome is unknown.
- The default `lane-done` check reports current-launch completions to their owning orchestrator, including
  owners on another host. Unit changes such as a launch, stop, restart, finish, move, session change or
  `title` command schedule a pass 60 seconds after the service observes the change, even during a tick.
  The earliest deadline stands, so lanes that finish close together can share a message. If a tick is
  still running at the deadline, the next background poll after it finishes can run the pass.
  Startup also checks for unreported results. Storage maintenance, framework
  bookkeeping, automatic title updates, alias and orphaned-job retirement, health counters, report marks,
  message delivery and observations leave the schedule unchanged.
  A full tick that reaches the enabled check looks again for eligible unreported results, including
  reports the change-driven pass missed, regardless of the schedule or remote holds. Health processing
  can end earlier, for example if a unit revision changes. Both kinds of pass record retry deadlines
  during the completion check. A later check or status collection can fail without losing the retry.
  Each pass groups local results by owner and splits them into hook requests within the 1 MiB limit,
  including settings and space for hook state. Each owner receives at most 12 results in one message.
  Each entry leads with the framework role and reference, then status and short summary,
  including a review verdict when reported. The lane name follows in brackets. Lanes without
  framework task metadata lead with their name. Up to two blocking questions with
  recommendations follow the summary unchanged.
  Terminal readiness, the automatic nudge setting and the completion gap still apply. A refused
  send leaves the results eligible. Local queue admission records the reported launch on
  each lane atomically with the message. Unconfirmed input stays with the original
  delivery operation and cannot trigger a second wake for that launch. The pass
  continues with other owners and maintenance even if delivery is unconfirmed.
  Remote reports use the authenticated service bridge, with at most eight requests in flight under
  one five-second deadline. Attempt order rotates between passes, and each request gets a bounded
  share of that deadline. The lane host retains the result until the owner host acknowledges queue
  admission. The owner records each remote lane launch atomically with that admission; a lost reply or
  service restart therefore repeats only the acknowledgment. Unconfirmed input remains attached to the
  original delivery operation. An owner host that is still inside the gap answers with `retry_after_s`, and
  the lane host waits for that owner's deadline even when another owner is due sooner. If the reply
  omits `completions` or the list cannot be decoded, the lane host honors `retry_after_s` but accepts
  no receipts or redirect from that reply. An unreachable host
  is retried after one minute. A backlog alone schedules another attempt only after the owner acknowledges
  progress. A reply that leaves rows unacknowledged without `retry_after_s` or `moved_to` holds that
  destination. This can happen if the owner is closed, missing or paused, the check is disabled or does
  not apply to that owner, or the host runs an earlier version. Held rows stay unreported. A change-driven
  pass skips the destination while the set of lane and launch IDs it reads is unchanged. The pass
  reads in groups of eight and stops selecting lanes for a parent once it has more than 12 results,
  so it can see up to 20 per parent.
  A stopped lane still settling schedules another pass in one minute even for a held destination.
  An interrupted result can then change the set and trigger a new offer. The lane host keeps deadlines
  and holds in memory for current routes. The full tick clears them when it runs the check. After a
  service restart the lane host rechecks unacknowledged results.
  Move-source records are not forwarded, and lanes with local owners keep the local path. Each
  pass starts at the host recorded for the owner. If the owner has moved again, that host answers
  `_lane-done` with `moved_to` naming the next host. Its `completions` list acknowledges only
  the offered lane and launch IDs for which it holds receipts. Queue admission and the move lease
  exclude each other.
  The lane host accepts a redirect only from the peer it asked about this owner. The destination
  must be another host in the lane host's own inventory. The lane host first sends `_lane-done`
  for the same owner ID with an empty list. It sends the remaining results only when the destination
  confirms the owner is open by returning an empty `completions` list without `moved_to`.
  Other fields may be present.
  If the probe returns another move, the lane host checks receipts there
  using only owner, lane and launch IDs, then probes the next host for any outstanding results.
  Any other response or failure ends the attempt and leaves unacknowledged rows unreported.
  Each batch follows at most four redirects within its share of the five-second deadline.
  A cycle, an invalid redirect, a longer chain or an unreachable host schedules a retry after one minute.
  The move snapshot copies the owner's receipts into the optional `remote_reported` array in
  `carry.json`, alongside runner steps and decisions. Each entry is a `lane_id:launch_id` pair.
  With no receipts, the file and import request keep their earlier byte order. When resuming
  an interrupted snapshot, the source adds receipts only if the file matches the earlier
  snapshot byte for byte. It leaves conflicting files untouched and refuses the snapshot.
  The source keeps its receipts after release and can still acknowledge retries. The destination
  merges the array into that unit's session state in the same transaction as the import. An absent
  array leaves existing receipts intact. Older receivers ignore the new field.
  With the receipt, the returning owner acknowledges a retry without another wake.

  Before reopening a former host's closed unit, the destination saves the closed record,
  redirect and session state, including the ordered receipts, in one local SQLite row per
  move reservation. This row survives service restarts. It stays out of the move record
  sent to peers because a full receipt history can exceed that record's 256 KiB limit.
  A repeated import keeps the original copy.

  After launch on another host, an abort confirms shutdown and records the closed unit,
  abort diagnostic and close event together before removing the pane. A missing terminal
  alone cannot prove shutdown. If the service exits before recording closure, a retry
  must confirm shutdown again. Once closure is recorded the destination can restart,
  skip the stop and finish removing the pane. It keeps the lease until the pane is gone.

  For issue 678, if the service exits after recording its intent to finalize an abort
  or expiry, the destination resolves the original intent with its saved evidence.
  A failed finalization stays failed. The final transaction releases the lease, name
  and capacity and undoes the imports. On a first import it redirects the closed unit
  to the source and clears the removed pane. On a return it restores the former record
  and receipts and removes the launches added by the move. The restored record
  keeps its pane only if the return never launched into it. Pending lane results can follow
  the old redirect again. Completing the move keeps the imported state. Either outcome
  removes the saved copy with the reservation.

  At freeze the source records the IDs of the unit's open and answered questions
  that are undelivered and have no delivery link (issue 689). In the same transaction
  it saves their status, marks them moving to the destination and increments their
  revisions. Only questions this move froze that are still moving to this destination
  travel with the unit. Release leaves the source copies marked moving. Source
  rollback restores only this move's exports.

  The destination records inserted questions, actions and retained session references
  under its reservation. When a question returns to a host that still holds an
  undelivered copy moving elsewhere for the same unit, the destination saves that
  copy and replaces it with the newer revision. An equal or older revision fails
  the whole import. Repeating the import leaves the first saved copy intact.
  Delivered answers and resolved questions stay final.

  Go restores the imported questions to open or answered and increments their
  revisions. Commit resolves only outbound copies omitted from the carry. Abort
  or expiry removes inserts and restores each replaced copy with its original
  status, target, revision, answer, author and times.

  An undelivered answer travels with its author and time. The move creates no
  delivery job on the destination, so the service there does not deliver the
  answer (issue 710). If the unit returns with the answer still pending, the
  original job can deliver it on the host where it was given.

  Only a forced deploy during a move can leave an upgrade to recover a previous
  build's freeze. When it first creates the export table, the upgrade adopts a
  source lease's undelivered moving questions if the target matches and the last
  update time matches a source freeze event for that move. If retention removed
  the events, the upgrade cannot recover those exports. If the clock stayed at
  its floor across two moves to the same host, an older copy can match the new
  freeze time. Later opens preserve even an empty export. Update hosts together.
  An older destination can still leave returning questions stuck.

  When retention changes an existing reference, the destination saves its original name
  and end time once. Aborting or expiring the move removes the inserts and restores
  those values after the last unit update. If another
  reference to the same session remains, title backfill starts again at offset zero on
  the most recently observed remaining transcript. Rollback also releases the runner
  hold for this move. Completion keeps the imported data. Deleting the reservation
  discards the bookkeeping in every case.

  After a first import aborts or expires, the destination keeps a closed record pointing
  back to the source. Lane results follow this redirect, and the sweep checks the source
  before treating a lane as abandoned. If the service already closed the unit, the abort
  diagnostic lets a retry finish pane cleanup. The final transaction replaces that
  diagnostic with the redirect without a second close event. If the unit is still open
  when finalization begins, the transaction closes it, releases capacity and emits one
  close event. It can close any open phase if the move has no destination launch or the
  matching launch is still in `intent` or `not_attempted`, but otherwise requires the
  unit to be `stopped` or in `launch_intent`.
  Both paths clear the session ID, imported receipts and conversation
  generation. Later updates cannot retain the discarded session again, and a new move
  can use the source's conversation revision.

  The schema additions allow either build to open the store. After an upgrade, the destination
  can close a first import using its lease and import operation. It can only undo inserts and
  retention changes recorded by the new build, and it can only restore a former record if the
  importing build saved a copy. After a downgrade the older build can discard unused rollback
  data when it releases the reservation. Wait for moves to finish before deploying
  (issue 680).

  There is a one-time upgrade exception. A snapshot taken by a build that did not carry
  receipts arrives without them. If the former host admitted a result but its acknowledgment
  was lost, a retry can wake the owner once more after a move to the lane's host.
  This exception cannot occur for snapshots taken once every host runs a build that carries receipts.
  On the lane's own host, the completion pass marks the matching launch reported before sending
  any remaining results. If the owner moved here, the lane's original host prefix on the parent
  does not prevent local delivery. The hook receives the owner's bare unit ID.
  Each owner retains up to 4,096 distinct remote launch receipts in admission order. On import,
  the source's order takes precedence for shared entries. Destination-only entries come first,
  oldest first, and the merge drops the oldest entries beyond the limit. Receipts saved by older
  builds use their stored order because their admission times are unknown. Admission accepts the
  whole batch and drops the oldest receipts to make room. If a result's acknowledgment was lost
  and the lane retries only after its owner admitted 4,096 later results, that result can wake
  the owner a second time.
  Forwarding starts one hour before a host first runs a version that keeps this start time. A lane that closed
  before the start is never sent to an owner on another host, because no mark shows whether that owner already
  knows. This is a one-time exception at that upgrade, and it also drops a result that was still waiting then if
  its lane had closed before the start. The start time is saved once and never moves, so later results
  remain eligible after the lane closes or the host restarts.
- Lane completions wait for `ticks.completion_gap_seconds` (default 60, at least 60) after the last framework
  message to that owner, not for `ticks.min_gap_minutes`. The check, the receiving host and queue admission use the
  same value. When the gap defers a result, the retry is due at the end of the gap. Time spent on
  later checks counts toward that wait.
  The check's own `every_minutes` does not apply to `lane-done`. The full tick uses
  `tick.every_minutes`. Other checks keep `ticks.min_gap_minutes` and their own intervals.
- The default `idle`, `stall` and `gate-due` checks are timed nudges. The first nudge of each kind keeps
  `tick.nudge_gap_minutes` (default 60) from the last framework message. While nothing changes, each
  nudge a check sends multiplies its own next gap by `tick.nudge_backoff` (default 2), up to
  `tick.nudge_gap_max_minutes` (default 480): 60 minutes becomes 120 after the first nudge, then 240 and 480.
  A backoff of 1 keeps the gap fixed. A maximum below `tick.nudge_gap_minutes` has no effect.
- The gap returns to `tick.nudge_gap_minutes` when something changed after that check's last nudge: any other
  message was delivered to the orchestrator, including an answer or a prompt typed in its terminal, or one of its
  lanes on this host started, restarted or finished. Timed nudges of another kind are not a change, and closing a
  finished lane is not a second one. A prompt typed within 30 seconds of a nudge cannot be told from the nudge
  itself. Lanes on other hosts count only through the messages they cause. `lane-done`, `pr-feedback` and answers
  never wait for this gap.
- `tick.check` requests for the timed checks carry `activity`, keyed by unit ID: `changed_at` in Unix seconds and
  `lanes`, a fingerprint of the owned lane launches and which have finished. Each check stores its last nudge
  time, its count of nudges without a change and that fingerprint, for up to 256 recently active unit IDs. A nudge
  that was refused does not lengthen the gap.
- The default `gate-due` check queries the last 24 hours of merges under each
  ownership label. The build runner appends the name its orchestrator had at
  launch to `labels.owner_prefix`. Older builds used the stable unit ID with
  the same prefix. After `airship rename`, labels with the former name still count
  for 7 days, for the 4 newest former names, unless another open unit now has that
  name. Each distinct label gets one query for up to 300 PRs. A PR number counts
  once even when it carries several labels.
- A successful main gate covers only merges **strictly before** the second
  when Git began fetching the default branch. The worktree intent saves that
  timestamp with the pin. Merges in the same second, between pinning and lane
  registration, or during the run count toward the next gate. Without a
  verified cutoff, the hook counts merges after the orchestrator started.
  Older intents without a fetch timestamp give no coverage.
- The service verifies the parent unit ID, active framework, built-in gate
  runner, detached default-branch pin and current launch's saved `done` receipt.
  It compares the device and inode of the owner's Git common directory with
  the lane's saved identity. A linked worktree shares that identity. A nested
  repository or a failed lookup gives no credit. PR prefixes, failures,
  unfinished runs and role tags alone also give no coverage.
  Closed lanes retain their receipts across cleanup and `lane-done` reporting.
  Each pass looks back through the longer of 24 hours and `gate.every_hours`
  and checks up to 256 receipts, newest fetch first. Git identity checks run
  off the async worker, once per distinct owner directory, with a shared
  five-second deadline and a limit of 256 directories. The hook remembers the
  latest verified cutoff, repository identity and nudge time for up to 256
  recently active owner IDs, including updates on ticks that send no message.
  It reuses a cutoff only while the repository identity still matches.
- Every lane records its owner at launch: `owner` is the launching unit's ID, prefixed with its host when
  that differs, or `operator`. Lanes may nest `lanes.max_depth` levels below an orchestrator (default 1);
  a deeper start is `role_refused`.
- `stop` and `close` also stop the unit's running lanes, nested and remote ones included. Without
  `--with-lanes` they refuse with `confirmation_required`; that error's `details` and the `--dry-run` result carry
  `running_lanes` (the count), `lanes` and `unreachable_hosts`. The unit stops admitting lanes first. Other hosts
  are then asked at once under one 3-second deadline, and their lanes get 20 seconds in total to stop. Then every
  local lane is marked stopping in one transaction before any is killed, so none sends a late report, and that
  repeats until no local lane runs. The result lists `stopped_lanes`, and `unreachable_hosts` whose lanes were not
  checked and do not block the stop.
- Close keeps the worktree and its caches when another open unit works there, even if stopped.
- Closing a resumable unit keeps its managed worktree. In a retained worktree, close removes a directory
  only when Git ignores it, it has no tracked files and its regular `CACHEDIR.TAG` starts with the standard
  signature line. Candidates are direct children of the worktree or of one of its immediate subdirectories.
  Cleanup checks directory identities, stays on one device and never follows symlinks. It inspects
  direct children before descending. Discovery stops at 16,384 entries, 32 findings or ten seconds
  and reports a limit once. Removal has a separate 15-second budget across all caches per close,
  with at most one million entries and 64 directory levels. The close result's `history.reason`
  records the unsaved-work check and cache outcomes. If removal stops early, `Partly removed`
  gives the allocated file bytes removed so far and the cause. Shared storage and snapshots can
  affect actual free space.
- A plain `lane run --worktree` uses the same unsaved-work check on every close path, even after its
  terminal disappears. Ignored output alone does not keep a disposable worktree or its temporary branch.
  Uncommitted work and unpublished commits keep the worktree. Only plain lanes keep a disposable
  worktree if the scan of ignored directories finds a `.git` entry or cannot finish within two seconds,
  one million entries and 64 directory levels. Cache removal also skips directories containing a `.git` entry
  or whose scan is incomplete.
- On a running host, `doctor` warns in `storage.worktrees` about managed worktrees without an open owner.
  It gives a remedy and includes the last known owner and close reason when available. It inspects at
  most 1,024 entries across the two managed path layouts and lists up to 32 worktrees within 500 ms.
  It skips directories that disappear, reports incomplete scans and states that size is not measured.
  It does not run Git.
- Stopping a recorded launch without a terminal reports the failed step. A terminal read failure may use
  verified terminal evidence to complete the stop. If that also fails, Airship reports the read
  failure unless it has identified processes with unproven ownership.
  Process-tree confirmation and stopped-state persistence failures return directly because terminal
  fallback cannot repair them. Errors retain the cause's code and details, with the failed step prefixed
  to the cause's message. Raw I/O diagnostics remain visible, and unconfirmed process-tree stops retain
  the reservation-held guidance.
- A dead or missing terminal alone cannot release a managed launch's reservation. On the same boot,
  two consecutive complete process scans must find no live root, saved descendant, session member
  or member of a tracked process group, including new groups in a descendant's session. A lookup
  returning `ESRCH` requires a fresh check of that PID. A validated boot change retires old process
  identities, including the launch client. Unreadable or conflicting identities keep that unit's
  reservation and diagnostic while other units continue to reconcile.
- For issue 705, a stop matches the recorded root and proven members by boot, user, process ID
  and native start time. It accepts a child after fresh reads of child and parent confirm the link.
  A lost link waits for another pass. A different identity for the root or a saved member fails the stop.
- A session or group belongs to the unit when the root or an accepted member led it and a proven
  process is still in it after the candidate listing. This accepts orphans even in a new group
  inside that session. The kernel reserves the leader's process ID while the session or group has
  members. An inherited session gives no authority over other processes.
- A matching number without that proof leaves a process unproven. Launch and runner-step records
  written before this check lack the per-member proof flag. Each live non-root legacy identity
  also remains unproven. Airship never signals these processes, adds them to the evidence or
  uses them to establish ownership. Each pass still saves proven members before signalling them.
- Unproven processes interrupt the two empty scans. Airship retries within the existing stop
  deadline and pass limit, then reports up to eight process, group and session IDs (PID, PGID, SID).
  Stop, restart, close and reconciliation leave the unit in `launch_unknown` with the diagnostic
  and its reservation. A runner step remains unfinished. Destination abort withholds its closed
  receipt. A previous closed pane stays in place and the new launch waits in `launch_unknown`.
  Helper cleanup, sign-in cancellation and dependency commands report failure without a unit reservation.
- A marked interrupted runner can leave a wrapper and reconnecting client without proof of ownership.
  Startup keeps recovery pending while the stop is unconfirmed. When reconciliation records
  `stopped`, the service checks for a result or resumes the turn without waiting for the next health tick.
- When the terminal is missing, reconciliation checks for survivors without signalling them. A runner step
  keeps its root and descendant evidence under `launch_unknown` with launch authority revoked.
  Only a live unit can claim or dispatch a step. Releasing capacity checks the current execution
  in the same transaction. Once both trees are gone, a named `lane reap` can close the stopped unit.
- A stop accepted without `--with-lanes` never stops a lane on any host. A lane found later, for example on a host
  that was silent when the stop was checked, keeps running. `left_lanes` lists it as `{unit, reason}`, as it does a
  lane on another host whose stop failed.
- Lanes are matched on the owner's unit ID whatever host prefix they recorded, so a moved orchestrator still owns
  the lanes it left behind.
- Finished lanes go to history by themselves. A pass on every fast tick (`tick.fast_seconds`, 60 by default)
  closes lanes that stopped at least 30 seconds ago, up to 32 per pass, so a backlog drains in batches. A lane is
  finished only when its current launch has a recorded result, or it was stopped on request. If the runner wrote its
  own `result.json` but died before reporting it, the pass records that result first. The close is accepted only
  while the lane is still stopped on the launch that was checked, so a lane restarted meanwhile is left alone.
- A lane that stopped without either, for example in a reboot, is interrupted. It is never closed by itself: it
  stays listed, `restart` resumes it from its checkpoint, and `lane-done` tells its owner once.
- A stopped lane stays in `status` and `ls`, even without `--all`, until it is really closed. `stopped[]` never
  counts lanes. Until the first check its `reason` is the recorded one, or says that it is about to move. After that `lane.held` is null or
  `{reason, message}`, with `lane.status` `needs_input` and the same message in `reason`:
  - `question`: an open decision, or a `blocked` result that no message to its owner carries yet. The lane is held
    until that message is queued, so an owner that is busy, closed or on another host never loses the question.
  - `interrupted`: stopped before it reported a result.
  A lane that waits to resume after a service restart is not held: its `lane.status` is `working` and its `reason`
  is "Resuming after a service restart." It is never closed meanwhile.
  - `unsaved_work`: uncommitted or unpushed work, checked again every five minutes.
  - `close_failed`: closing failed; it is tried again every five minutes.
  `close` releases a held lane and leaves its workspace on disk.
- `lane-done` also reports results of lanes that already closed, for as long as their owner is open.
  Unacknowledged completions are paged independently of the closed-history count, with no age limit
  after the start of forwarding, so closing never waits for a busy owner.
  `wait --until exited` also accepts a closed lane.
- Stopping or closing an orchestrator closes all its finished local lanes (`reaped_lanes`); lanes on other hosts
  follow through their own host's pass. Unsaved work is never deleted: `kept_lanes` lists each closed lane whose
  workspace stays on disk, and its history row says why in `reason`. `asking_lanes` lists each closed lane that
  still had a question, with the question as `reason`; `history ls` keeps it in `result.blocked`. Interrupted lanes
  stay open and are listed in `interrupted_lanes`, unless `--with-lanes` is given.
- The parent waits for its local stop and close jobs. A lane waiting for acceptance or held by a move
  keeps the parent pending while its siblings proceed. If a lane has an unfinished intent but its job
  is missing or cancelled, the service leaves the lane open and reports the failure in `kept_lanes`.
  Each child gets at most one attempt per pass. Health checks and urgent passes honor the same retry
  deadline, including the increasing delay after a store refusal.
- A stop or close records history with its terminal state. `history forget` remains available while
  completion is pending. If the row is missing, a retry rebuilds the result from the saved unit
  without repeating the launcher action or writing history. The stop result has a null `history_id`,
  and the close result has a null `history.id`. Forgotten records stay out of `history ls`.
- The service keeps each question from the time it queues a lane close until the parent completes.
  Workspace reasons come from committed close diagnostics. Older operations without saved questions
  report any still outstanding.
- An unsaved lane whose owner is already gone is held for one hour, then closed the same way. An owner on another
  host counts as gone only when that host answers that it closed there and did not move. An unreachable host, or an
  owner with no record, does not. A move lease makes a closure provisional. The local sweep checks the lease
  together with the closed record, and a remote host withholds the closure while the lease remains.
- `lane reap` skips a lane with unsaved work and gives the reason in `skipped`. Without a name it also skips
  interrupted lanes.
- `lane.status` is computed when read, never stored: the first match of `needs_input`, `ci_failed`,
  `changes_requested`, `merge_conflict`, `mergeable`, then `working` or `idle`. `lane.no_checks` flags an open PR
  that has reported no checks for 15 minutes.
- `pr-feedback` tells a lane, or the owner of a finished one, about failed CI, requested changes and new comments.
  PR facts of a closed lane are followed for an hour, and for as long as its PR is open, while its owner is open.
  A finding counts as seen only once its message is queued; a refused send raises it again on the next check.
  A queued message is checked against current facts before delivery and withdrawn when it no longer applies. A PR
  gets at most 10 comment-only wakes in a row; a CI failure or requested change starts the count again.
- A lane restarts automatically at most 3 times in 5 minutes, also when it resumes after an interruption.
- `tick.check` requests carry `sleeps`, a list of `[from, to]` Unix-second intervals the host spent
  asleep since the service started (at most 256). Subtract them before comparing an age with an
  idle or stall limit, as the default `idle` and `stall` checks do.
- A resolved unit `effort: null` means unknown / runtime default; no effort flag is passed. Adoption records absent model and effort argv flags as null, preserves their absence through reparent and restart, and does not fill them from launch defaults.
- `activity` ∈ `starting working needs_you asked idle shell running refreshing stopped done failed moving unknown`.
- A lane run by a framework runner has no input box, so its `activity`, `reason`, `blocked` and `turn_active` come
  from its recorded steps, never from its screen. It is `working` until the runner exits. An open step has
  `turn_active: true`, an empty `reason`, and `since` set to when the step began. Before, between and after steps
  `turn_active` is false and `reason` says what the lane is waiting for.
- Reading a transcript keeps a rolling window of the latest events (at most 1,024 events and 4 MiB). A long
  conversation is still fully read, so its length never sets `observation_complete: false` or holds its queue.
- Compaction is not a turn. An idle conversation stays ready after it; one that compacts during a turn stays
  `working` until that turn ends. The transcript's own record of a finished compaction ends it even when the
  hook that follows is lost, so a message held for the compaction is released either way.
- `role` ∈ `orchestrator lane agent`; `origin` ∈ `launched adopted moved`.
- In status and show, `caps.refresh` indicates whether the unit and adapter support Refresh Context. The input gate still applies. Immediate compaction uses normal synchronous delivery and keeps the current session. For a runtime that cannot be refreshed, the service explains why in `caps_reason`, refuses both immediate and queued requests with `no_refresh_cap`, and skips automatic attempts.
- A handoff refresh moves through `refresh.phase`: `handoff`, `clearing`, `resuming`, then `""`. A phase ending in `_intent` is recorded before its input is submitted, so a restarted service finds the earlier submission instead of repeating it.
  - The clear is sent only when the session is idle, nothing else is queued, and the handoff file was written during this refresh and after the latest input. Otherwise Airship waits, or asks for the handoff again up to `refresh.max_asks` times. A clear that cannot be sent at once is withdrawn and the handoff is checked again.
  - The resume text is sent only after the clear's `control_receipt` names the session the same process now reports, and only to that session. An unconfirmed clear is never repeated.
  - A session change schedules a new observation immediately, and about once a second after that until one is saved. A lost or rejected observation does not leave the session `starting` until the 30-second fallback read.
  - A refresh that stops early withdraws its unsent input, records the reason in `refresh.failure` until the next refresh, and adds a `refresh_giveup` event with the same text.
  - Input queued in the moment between the clear being sent and confirmed belongs to the old conversation. It stays in the queue and is not sent to the new one.
- `caps.auto` controls access to Auto Nudges independently of adapter refresh support. Clients reading older frames fall back to `caps.refresh`. The top-level `auto` field reports the current setting.
- Both tick modes and status reconcile `derived:*` context limits with the best known session window. Observation updates preserve explicit limits and never initiate refresh or restart. If a reduced derived limit is already below usage, automatic handoff refresh waits for the next ordinary Stop hook and its existing cooldown checks.
- `move`: `{id, role:"source|dest", phase, peer, state:"active|rolled_back|frozen|release_pending|done", outcome, failed_phase, error, hint, warnings, since}`.
  Recent failures retain their reason and remedy after recovery. A failed move that kept the original source process uses `state:"rolled_back"` for attention even when its authoritative source record is `cancelled`; explicit user cancellation without an error remains `done`.

**blocked** (schema `blocked`): `{kind, text, options[], fingerprint, since, source}`;
`kind` ∈ `permission question bypass_confirm trust login picker setup input_held`; `source` ∈
`hook session screen queue`. `input_held` means the input box of an idle session holds text while a
message is pending or the latest one is unconfirmed; `text` gives the cause and the action to take.
Native sign-in-required and expired-authentication screens use `kind: "login"` with
`activity: "needs_you"`, even if an input composer remains visible. These use the same blocked
notifications and sign-in recovery UI as other login blocks; authentication words in ordinary
assistant output do not imply a block. `since` is when the dialog was first seen: it stays the same while
the `kind` and `fingerprint` do, so a dialog left open is not saved again on each poll. A block without a
fingerprint must also keep its `text`.

`setup` means agy's first-run setup covers an Antigravity session and takes its typed input. The
unit reads `activity: "needs_you"`, `options` is empty, `dialog --choose` and `interrupt` send no key,
and the operator finishes the setup in Terminal. The setup has two pages: a color scheme, then the Terms
of Service with a consent box for data collection that can already be ticked. agy 1.5.29 records both
together as `onboardingComplete` and `consumerOnboardingComplete` in
`<gemini home>/antigravity-cli/cache/onboarding.json`, so finishing it once covers later sessions in that
account home. No launch flag or environment variable skips it: `--settings` rejects the key, and neither
`colorScheme` nor `AGY_CLI_THEME` has an effect. Airship never writes that file, not even in an account
home it creates, because doing so would skip the terms and the data choice on the operator's behalf.
In a short terminal part of a page is enough: its button and key hints under any recognized part of the
page, or its heading at the top of the screen with a recognized part below and no input box.

**other** (schema `other`): a pane airship doesn't manage —
`{id:"default:%7", server, socket, target, session, window, pane_id, pane_pid, command, cwd,
runtime, session_id, activity, activity_reason, activity_since, last_line, blocked, permissions,
adoptable:{in_place, reparent, reason}}`.

**decision** (schema `decision`):
`{id:"d-<12 hex>", host, asker, created, status:"open|answered|moving|delivery_unknown|resolved", moving_from_status,
moving_to, question, recommendation, options[], context, answer, answered, answered_by,
delivery:"pane|poll", delivered, delivered_at, delivered_via, asker_live, age_s, delivery_pending?, delivery_hint?, delivery_error?, resolved_at?}`.
`asker` is `{kind:"unit", unit}`, `{kind:"external", label, caller_host, via_unit}` or
`{kind:"core", label}`. `delivered_via` ∈ `send hook_stop hook_session_start tick poll`.

**history** (schema `history`): `{id:"h-<12 hex>", host, name, role, runtime, cwd, session_id,
started, closed, exit, last_line, model, tags, origin, moved_to, move_id, adopted_as, resumable}`.

`history ls --json` records and the history records inside `show --json` also carry `tokens`,
`tokens_complete`, `token_kinds`, `requests` and `cold_requests`. These reads look up each
record's runtime/session pair in the session index at command time, with the same bounded
transcript ingestion as `usage`; they add no periodic work or retained collection. The token
kinds and request counts have the same meaning as usage unit rows. Unknown counts and the
unavailable split are null; unknown individual token kinds are absent. A missing, unreadable,
partially indexed or invalid transcript reports null tokens and `tokens_complete:false`, never
zero. Session totals include resumed work and are not restricted to the lane's lifetime. Only
reachable hosts contribute records. The command catalog has no standalone `history show`;
`show` carries the corresponding history records. Text history rendering is unchanged.

**check** (schema `check`) — one shape for `doctor`, `host check`, `framework validate` and
`move check`: `{id, area, level:"pass|info|warn|wait|fail", title, detail, remedy, command[],
operator_only, leavable}`. A report's `verdict` is `fail` > `wait` > `warn` > `ok`.
Doctor ids are extensible strings. macOS adds `power.sleep`, `power.autorestart`,
`power.womp`, `power.filevault` and `scheduler.login`; unreadable shared probes use
`power.battery` or `power.settings`. Each row includes its level and remedy.
Mesh route rows (`mesh.<source>.<peer>`) report reachability independently of the peer's health;
nonpassing peer checks retain their detail/remedy under `mesh.<source>.<peer>.<check-id>`.
Workers use a terminal read-only `doctor` hop with no flags or stdin for peer checks,
the sole exception to the transport call forwarding guard. Blocked calls return usage
`bad_args` and do not receive the mesh SSH remedy. No check fields or schemas change.
Runtime login details identify managed versus shell context; macOS split-store diagnostics
contain classified status only. The check shape is unchanged.

**chip**: `{text, tone:"ok|warn|bad|info|muted", url?, hint?}`.

## 8. Read command outputs

Each read command's `data` is described in its schema's `$defs` under `data_<command path
joined by _>` (for example `airship schema unit` → `$defs.data_peek`). The command catalog names
the schema in `output_schema`.

| Command | Schema | `data` |
|---|---|---|
| `status` | `status` | `{ts, hosts:[host]}`; each host: `id, label, reachable, ts, version, os, metrics, capacity, permissions, tmux, units[], other[], decisions[], history[], moves[], events[], framework{}, roster_at, config_stale, truncated, error`. Frames carry absolute timestamps only (`framework.updated_at`, never an age), so an unchanged host repeats exactly and a watch emits `host_beat`. `--no-history` replaces `history[]` with `history_count`; read the rows with `history ls`. A host frame is at most 256 KiB: stopped units are left out and counted in `stopped_omitted`, lanes that are not held first, then other roles and restartable units, oldest first within each. The count is rounded up to a multiple of 16 so small changes keep the same units (`ls --all` lists them all). By default stopped units are not listed at all: `stopped[]` counts them as `{host, owner, role, count}`, and `--all` returns them. Then live units lose their largest `last_message` fields and after those their largest `queue` fields, named in the unit's `fields_omitted`; an omitted queue is unknown, not empty, so read it with `queue ls`. The unit keeps the queue's revision in `queue_revision`, so a queue change still changes the frame: read again when it passes the revision you hold; a frame that still does not fit is an answered `store_busy` error. `--brief`: `id, label, reachable, version, metrics, capacity, permissions` only. Unreachable host: `reachable:false` and `error:{code, message}`. |
| `ls`, `lane ls` | `unit` | `{units:[unit], stopped:[{host, owner, role, count}], other:[other]}`; stopped units are only counted unless `--all` or `--dead` is given, except lanes, which stay listed until they close into `history ls` |
| `show` | `unit` | `{unit, spec, decisions[], exec, result, paths, history[], exit?, finished?}` |
| `transcript` | `transcript` | `{unit, host, runtime, session_id, events[], before, cursor}` (§8.1) |
| `peek` | `unit` | `{unit, host, target, activity, lines[], captured_at}` |
| `wait` | `unit` | `{unit, until, met, activity, waited_s}` (timeout: exit 5 with `met:false`) |
| `history ls` | `history` | `{records:[history]}`, newest first. Each row keeps `owner` and `owner_title` after the owner closes; `--owner ID` filters by the owner's unit ID or `operator`. `owner_title` is null for an owner recorded only on another host: look its ID up in that host's rows. Lanes add `result` (`status`, `summary`, `blocked[]`) and `reason`. |
| `decisions ls` / `get` | `decision` | `{decisions:[decision]}` (oldest first) / `{decision}` |
| `dialog` | `blocked` | `{unit?, blocked, screen_tail}` (with `--choose`: `{unit, result:"chosen", chose, option, cleared:true}`) |
| `doctor` | `check` | `{verdict, checks[]}` |
| `host check` | `check` | `{hosts:{<id>:{verdict, checks[]}}}` |
| `framework validate` | `check` | `{identity, verdict, checks[]}` |
| `host ls` / `show` / `permissions` | `host` | see the schema |
| `version` | `host` | `{version, schema, framework_api, move_api, python, platform, zipapp}`; native responses retain compatibility fields `python:null` and `zipapp:null`, or omit them. Neither field names a required interpreter/archive; native host deploy likewise reports `python:null`. |
| `server rehost` | `host` | The server object plus `files_outside_home:[path]` (recorded external service files). |
| `server status` | `host` | the host `tmux` object |
| `config get` / `validate`, `repo ls`, `framework settings` | `config` | see the schema |
| `runtimes ls`, `models ls` | `models` | see the schema |
| `runtimes update` | none | `{updates:[{host, runtime, previous, version, state, units, error, warning}]}`; see [Runtime updates](#runtime-updates) |
| `models defaults` | `models-defaults` | `{host, role_runtimes, runtimes:{<rt>:{<role>:{model, effort, ctx_window, ctx_limit, sources}}}}` |
| `tiers ls` | `tiers` | `{default, order[], role_tiers, tiers:[{name, use, effort, model, options[], source}]}` |
| `role ls` | `roles` | `{roles:[role]}` |
| `framework ls` / `show` / `diff` | `framework` | see the schema |
| `framework describe` | `framework-describe` | `{identity, source, extends, roles[], tiers[], settings[], ticks[], warnings[]}` |
| `move check` | `move-report` | single destination `{verdict, unit, from, to, when, plan, checks[]}`; `--to all` `{unit, from, source, hosts:{…}}`; `--to auto` adds `considered[]` |
| `move ls` / `show` | `move-show` | `{moves:[…]}` / `{id, src_record, dst_record, report, events[], phases[], recovery[], kept[]}`; see [Folders a finished move leaves](#folders-a-finished-move-leaves) |
| `move wait` | `move-result` | `{move_id, unit, from, to, outcome, target, session_id, seconds, phases[], report, notes[], left_behind[]}` |
| `commands`, `help`, `guide`, `schema` | `commands` | see the schema |
| `whoami` | `whoami` | §6 |

Other schemas: `manifest` (a move bundle manifest), `config` (the `config.json` file),
`framework` (the `framework.json` file, API 1), `hook-events` (normalized runtime hook events),
`audit` (one `audit.jsonl` record).

### How a host builds status

Within one full status build, decisions keep their original order and use one observation time.
The host looks up each asker in the saved units, including retained units. The first matching ID
supplies the name. It reads pending attempts once per distinct unit asker and uses the first match
for each decision. An external asker's `via_unit` supplies a display name only.

The host and its units share one collection result per resolved framework identity. Collection
failure leaves the last successful chips and data visible. The host lists its collection error
first, followed by failing checks in configuration order. A missing host framework yields a null
identity and an error. A unit whose framework cannot load gets null framework data. Other
frameworks still supply their own units. Each build releases the lookup tables and processes
one asker's attempts and one additional framework result at a time.

### How a project's history travels

`dest.repo` in `move check` says how much of the project's Git history the destination lacks, and
`plan.workspace.history_mb` is that size, null when it is unknown. Above 100 MB the check fails when it is over 16 GB,
or when either host has less free space than twice that size plus 1 GB.

- The destination looks for commits it already has: in the same path, in the main checkout of a linked worktree, and in the folders of its units. It uses only complete copies.
- From 4 MB on, the missing history goes ahead in parts while the session keeps working, and `move show` says how far it is. A lost connection or a service restart continues it.
- Once the session stops, only commits made since then are sent, at most 100 MB. More than that is refused before the stop.

### Where a returning session lands

A session that moves back to a host lands in the folder it last left there, on its branch, instead of in a new
`moves/<id>/workspace`. Only files that differ are replaced. Ignored files, other branches and the stash stay.
`dest.path` in `move check` names the folder, or says why it cannot be used. `--workspace` always wins.

The session gets a new folder, and the original stays as it is, when:

- a file, the commit or a staged change differs from the copy kept when the session left. That copy is `moves/retained/<id>`, kept for `moves.retain_days`; without it the folder cannot be compared;
- the folder was removed or replaced, is on another disk than `~/.airship`, or is reached through a link;
- another open session works in it, or the runtime does not trust it;
- a Git operation is unfinished there, the session's branch is open in another linked worktree, or that branch has commits the session lacks;
- the session brings a file where the folder has an ignored one of its own, or one renamed only in letter case.

The original is changed only after everything is on its disk, and Git's own `HEAD.lock` and `index.lock` are held
meanwhile. Replaced files are kept in `moves/<id>/original`. When a step fails or the move is called off, every file,
branch and staged change is put back, and a file that was changed since is kept in `original/after`. A project that got
new commits, another branch or other staged changes since, or that another open session works in by then, stays as it
is; `kept` says so and cleanup tries again. A folder that is replaced by another one before the session starts there
fails the move. A session started outside Airship in the same folder is not noticed; what it changed before the return
is.

### Folders a finished move leaves

Each host cleans only its own `~/.airship/moves/<id>`, after a move finishes and otherwise at most
once an hour, up to eight moves at a time. This also clears what earlier moves left.

| Finished record on this host | Removed |
|---|---|
| Destination, `committed` | `bundle`, `precopy-destination`, `ahead`, `history`; `workspace` always stays |
| Destination, `aborted` or `expired` | `bundle`, `precopy-destination`, `ahead`, `history`, and `workspace` only when it is empty or equals the bundle's manifest |
| Source, `released` | `precopy`, `ahead`; the bundle stays in `moves/retained/<id>` for `moves.retain_days` |
| Source, `rolled_back` or `cancelled` | `bundle`, `precopy`, `ahead` |

- Nothing is removed while a rollback is pending, either role on this host is unfinished, or a step is intended or has an unknown result. A destination fenced by a forced rollback waits until it learns that reconciliation is complete.
- A `workspace` equals the manifest only without other files, ignored ones included, and without a commit, stash, tag, branch, linked worktree or submodule that exists nowhere else. It stays when it cannot be compared, or when any unit on this host, closed ones included, works in it. It is compared before `bundle` goes, and a difference is recorded in `workspace-kept`. A comparison that fails is tried again on later passes; `bundle` waits for it for at most `moves.retain_days`.
- An empty `workspace` of an aborted or expired move goes without a comparison, even when `bundle` is already gone, unless a unit works in it. Only an empty folder can be removed this way.
- `arrival` is undone first for an aborted or expired move. It goes `moves.retain_days` after the move finished, and only if every part was put back or placed no file. It always stays while a file remains in `arrival/*/before`, even if the undo is marked as finished: a file that changed after the move is not overwritten, so that is the only copy of the original.
- `original` is put back first for an aborted or expired move. It goes `moves.retain_days` after the move finished, and stays while the folder could not be put back, or while `original/after` holds files that were changed before that.
- A folder is renamed to `.removing-<name>` before it is deleted, so the next pass finishes an interrupted removal. Links are neither followed nor removed.

`kept` in `move show` lists each folder still on the answering host as `{name, path, reason, until, error?}`.
`until` is the Unix time from which it may be removed, or null when it stays. `kept` is absent if the list cannot be made.
`error` says why the last cleanup of that folder failed and goes once a cleanup succeeds. The next pass also drops it when the move has nothing left to clean up. It is held in memory: after a service restart it is absent until a cleanup fails again.

### Models and tiers

`tiers ls --json` returns the framework default name (or null), `order` and matching rows
in framework order followed by custom names sorted by name. `source` is `framework`,
`override` or `config`. The `effort` and legacy `model` maps have nullable values per
runtime. `role_tiers` maps role names to effective defaults, also shown as `role ls`
rows' `default_tier`. Read `config get --json` for the stored `config.tiers` and
`config.role_tiers` before editing so inherited fields stay inherited.

```sh
airship tiers set review '{"use":"inspect patches","effort":{"codex":"high"},"options":[{"runtime":"codex","model":"m-1","provider":"relay"},{"runtime":"antigravity","model":"m-2","effort":"medium"}]}'
airship tiers role review review
airship tiers role review
airship tiers rm review
```

`tiers set NAME JSON` creates or replaces `tiers.NAME`. Send `definition` as a string
containing a JSON object. A missing definition, a non-string argument or invalid JSON
leaves the stored tier unchanged. The fields `use`, `effort` and `options` are optional.
Include existing per-runtime records from `models use --tier NAME` to keep them.
Both replacement and removal discard omitted records.
Each host allows 32 effective tiers and 16 ordered options per tier. A write is refused only
when it raises the tier count past the limit, so existing tiers stay editable after a framework
change exceeds it. `tiers ls` then still lists all tiers and includes a `tier_limit_exceeded`
entry (`code`, `message`, `hint`) in `data.warnings`. A write is also refused when it leaves a role
that is limited to one runtime, or that has no runtime, with a default tier whose options it
cannot use. This includes defaults inherited from the framework. Each option requires
`runtime` and `model` strings and accepts optional `provider` (ID only) and `effort`.
`tiers role ROLE [TIER]` sets or clears `role_tiers.ROLE`. Reset or reassign references
before removing a custom tier. `tiers rm NAME` deletes the record, restoring any framework
definition. Local controller writes return config edit data including `key`, `value` (null on
removal), `revision`, `pushed`, `remote_pushed` and `stale`. Reload after a successful edit.

For `lane` and `start`, an explicit tier takes precedence over a resolver result, then the
configured role default, then the framework role default. With no options, existing per-runtime
model settings apply. Otherwise a fixed role runtime, `--runtime`, `--model` and
`--provider` filter the list. Roles with runtime `none` cannot use ordered options
or configured role defaults. Resuming, adopting or reparenting an existing session
skips option selection and its account probes.
The first installed, signed-in match on the target host wins. A custom provider also needs
compatible metadata and a local key. Antigravity cannot report login status, so explicitly
select it by runtime or model. Unlisted combinations fail with `invalid_value`, unavailable
matches with `requirement_missing`. Explicit effort wins over option effort, then tier effort.
The launch records the effective choice for both sessions and runners. A move preserves
the selected model, effort and provider (including the runtime's own provider) unless
explicitly overridden. Fields resolved from an option have source `tier-option:NAME`.
The destination checks provider compatibility and its own key before accepting the move.

A framework tier may name a model per runtime. The default framework names only Claude's
moving aliases, so Claude Code resolves the newest model at each launch; other runtimes keep
their own default. A framework tier model is the last fallback: `--model`, tier options,
`tiers.NAME.RUNTIME.model` and `models.RUNTIME.*.model` pins all win over it, and it is not
sent to custom providers. It does take the place of the model in the runtime's own settings.
A move keeps the alias unless the destination has a pin. A model pinned in `tiers` or `hosts`
settings has source `tier-pin:NAME` and does not follow the unit to another host.

`models ls` and `launch-options` list what the runtime offers now. For Claude this comes from
its startup handshake: aliases first, then the models they resolve to. Models seen only in old
transcripts are marked `hidden`. If the handshake fails, the aliases in `--help` and observed
models are listed instead.

### Runtime updates

`runtimes update [RUNTIME] [--host ID|all]` runs each installed runtime's own updater and is
operator-only. `state` is `updated`, `current`, `failed`, `in_use`, `not_installed`, `unknown` (no
version could be read) or `would_update` (`--dry-run`). A runtime that a live, starting or
restarting unit or a headless turn uses is never updated: its row is `in_use` and `units` names
them, also in a dry run. Stop those units and run the update again. While an updater runs, new
launches, restarts and resumes of that runtime on that host return `busy`; moves retry and
headless turns wait. A `failed` or `in_use` runtime returns `partial` and keeps every row.
`warning` reports a model list that could not be refreshed after the update. A host runs one
update at a time (`busy`), and an interrupted update is never retried automatically.

`doctor --mesh` adds one `mesh.runtime.RUNTIME.HOST` row per reported version. It warns when a
host is behind, or differs from, the newest version installed on any reachable host. Hosts are
checked at the same time; one that does not answer in time becomes a failed row and the others
are still reported and compared.

## 8.1 Structured transcripts

## Command

```
airship transcript <unit> [--host H] [--tail N] [--before CURSOR] [--follow] [--full EVENT_ID] --json
```

- Reads the unit's runtime session file (Claude `projects/<key>/<session>.jsonl`, Codex `rollout-*.jsonl`,
  Antigravity `antigravity-cli/brain/<session>/.system_generated/logs/transcript_full.jsonl`, or
  `transcript.jsonl` beside it when that is absent; the runtime adapters locate each) and normalizes it. Read-only. `agent_safe`, scope `remote`
  (forwarded to the unit's host like `peek`), `AIRSHIP_CLIENT` honoured.
- After verifying the Codex rollout header, the live observer assembles each JSONL record
  across reads of at most 1 MiB. The record may occupy up to 16 MiB including its newline,
  matching transcript paging. This allows a first prompt with an inline image to establish
  the session. The observer releases larger buffers after each record or source reset.
  Invalid or oversized records still prevent the observer from certifying complete history.
- Default: the last `--tail` events (default 200). `--before CURSOR` pages earlier history.
- A runtime appending to the file does not fail a read, except a long `--session` read (below). The page covers the bytes that were read, which are
  compared with the file again before its cursor is issued, and later records arrive on the next read. A file
  rewritten in place during the read is read again within the store writer's retry bound, then reported as `busy`.
- `--session` reads come from the session index, which takes in about 8 MB per pass and repeats passes for up to
  2 seconds. Comparing the bytes already indexed with a file that has grown is not cut short by that limit, but
  one pass always follows it, so every read of a growing file makes progress. One read holds the store for at most
  the 2 seconds plus one pass and the comparisons before and after it. `usage` follows the same rule.
  Search guarantees the pass once every source has been checked; until then a reply can be partial with only
  checking done, and its cursor resumes there. A longer transcript
  can return `timeout` while it is first indexed, and so can a file that keeps being rewritten. Retry the same read:
  indexing continues where it stopped, including when the file has grown, once the bytes already indexed are
  compared with the file again. If they changed, the file was replaced, or a new delivery was recorded for the
  session, indexing starts over. A transcript that fits in one pass is indexed whole after each change.
  Search and `usage` do not repeat passes: a file rewritten while it is being indexed adds the warning
  `transcript_changed_retry` and the reply is partial. The next Search call on that cursor drops the warning, so a
  completed Search never carries it.
- `--follow`: emit the tail, then stream new events as the file grows, until stdin closes or the unit's
  session changes. Never busy-poll: block on file growth (kqueue/inotify where available, else a sleep of
  at least 250 ms between stat checks), and exit cleanly on EOF of stdin or a broken pipe without a traceback.
- `--full EVENT_ID`: one event with untruncated `text` / `result.text` / `result.diff`.
- In-place adopted units resolve through the runtime adapter using the recorded session ID,
  working directory and observed transcript path, falling back to the runtime's configured home.
- An unavailable transcript returns an empty list and optional `reason`: `session_unknown`
  (no exact session identified), `transcript_missing` (known session but no file), or
  `runtime_unsupported` (no transcript runtime). A known `session_id` is retained even when
  the file is missing. An available empty file has no reason. Unavailable `--follow` returns
  this same final envelope immediately. A missing unit uses the existing not-found exit.
  Clients keep Chat visible with the reason and an explicit Open Terminal action.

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

For Claude, tail, `--after` and follow reads carry an optional `turn_output_tokens`: output
tokens the main conversation has received since the last user prompt. It is in `data` on a page
and beside `data` in `event` on a stream line. A change alone does not emit a line; the next
line carries the current count. Agents' tokens are not included.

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
    "status": "running | interrupted | ok | error | unconfirmed",
    "progress": {"steps": 12, "latest": "title of the agent's latest call", "status": "running | ok | error | interrupted"},
    "result": {"text": "truncated output or null", "diff": "unified diff for edits or null", "exit": 0}
  }
}
```

- One `tool` event per call. When its result arrives, the CLI re-emits the event with the same `id`
  and the result filled in. When the call predates the resume cursor, the delta
  carries `"update_only": true`. Replace a retained call by `id` at its original
  position. An unseen update must wait for the page containing the call. Calls
  first emitted with their result in the same batch are ordinary insertions.
- `unconfirmed` means the runtime recorded that a call ended without saying how. It is neither
  success nor failure.
- `progress` is optional and appears only on Claude `task` calls. `steps` counts the
  agent's tool calls. `progress.status` describes the agent, so it can stay `running`
  after the call itself returned `ok`. Later changes re-emit the whole event with
  `"update_only": true`. The agent's own messages and calls are never emitted as rows.
- `notice`: compaction, interruptions, runtime errors, session start. Short text.
- Each `text` and `result.text` is capped at 16 KB and each diff at 64 KB, with `"truncated": true`.
- Unknown record types in the runtime files are skipped, never fatal.

## Interaction (existing commands, unchanged)

- Send a message: `airship send <unit> --text TEXT --json` (through the ready gate).
- A blocking runtime dialog (permission prompts): the status feed's `blocked` field says so; read it with
  `airship dialog <unit> --json` and answer with the existing choose path.
- Interrupt the current turn: `airship interrupt <unit> --json`; preserve the session.

### Paging and stream details

`--full` returns the usual data object with exactly one item in `events`. It cannot
be combined with `--follow` or `--before`. Unknown event ids, invalid or stale cursors,
and nonpositive tails exit 2 `invalid_value` (incompatible flags: `bad_args`). No new
error codes are introduced. Pages are chronological; tools occupy their call position
and contain the latest available result. `before` is null at the oldest page. Cursors
are opaque, session-scoped tokens; `cursor` identifies the newest event read.
`--full` lifts text and diff caps; tool inputs remain compact. Caps count UTF-8 bytes.
Inputs above 8,000 bytes become a single `preview` field containing up to 8,000
bytes of serialized JSON. Chat labels this preview separately from result truncation.
An explicit turn interruption marks unresolved foreground calls `interrupted`.
Their outcome remains unknown. Calls marked `run_in_background` or `background`
remain running. A later result updates the original row by call identity within
the pending-call replay window. When that window fills, the oldest interrupted
calls are evicted first so running calls can still receive results.
Missing timestamps normalize to 0.0. Missing output, diff and exit status are null.

Follow emits the selected tail and then new or updated events. When more events arrive
between polls than fit in the tail, follow drains successive batches in file order.
Each batch finishes the current native record before advancing its cursor so events
from one record stay together. A burst alone within the cursor byte window does
not invalidate the conversation. A one-shot `--after` read still returns a fresh
tail with `reset` when the delta exceeds the requested count. Each line also carries
the standard outer `command` and `host` and an event timestamp, as other CLI streams do.
It ends with the normal success envelope on stdin EOF or session change; consumers
identify event lines by the absence of `ok`. A broken output pipe exits 0 quietly.
File truncation or replacement resets the list and replays the current tail.
The reader replays up to 8 MiB of pending calls before the resume cursor. If a new
result cannot be correlated, `--after` returns a fresh bounded tail with `reset`
and follow emits `transcript_reset` before the replacement events. Replaying older
records to rebuild pending calls does not itself trigger another reset.
Resume cursors for follow and `--after` cover complete native records from the first
returned event through the emitted offset, retaining up to the latest 64 MiB.
An in-place rewrite of that range resets the page even when the header, inode and
length stay the same. Appends outside the range keep the cursor valid. An incomplete
trailing record waits for its newline. Idle validation tracks the observed file
length separately from that complete-record boundary. If the file changes during
a cursor read, the reader retries once before reporting a revision change.
A new unit session emits `transcript_reset` and ends the subscription. Reconnect to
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
is unchanged. Turn interruption is exposed by `interrupt`; lifecycle Stop remains a separate action. Schema: `airship schema transcript`.

## 9. Compatibility

- A major change bumps `schema` (`airship/v2`). A controller that receives a remote envelope with
  a different major exits 6 `version_skew` with hint `airship host deploy <id>`.
- Minor versions only add: new commands, new optional fields, new codes, new event types.
  Readers ignore what they don't know.
- Removing or renaming a field, a code or a command is a major change.

`start [name] --idle` uses the existing start response: `unit` includes the chosen name, host and directory, and `resolved` includes model, effort and context. No new wire fields are required. `--idle` suppresses framework kickoff while keeping the role brief and launch policy; it uses the caller/selected directory unless `--worktree` is explicit.

Machine setup uses `host setup-prompt [TARGET] --runtime claude|codex` (`host-setup`
schema), returning `{runtime,target_hint,prompt}`. `host check --ssh ALIAS` returns
normal host check reports before registration, without installing anything. `host propose`
returns `{decision,check,hint}` and creates a normal decision with optional typed `action`:
`{kind:"host.add",host_id,ssh,check}`. Clients show its health checks in the inbox and the
requesting unit's conversation. `host approve ID --operator` is the controller's operator
boundary: it adds/deploys with Asks first, checks health and answers with the report.
It returns `{decision,delivery,reason,host_id,check}`. Failed attempts retain `action.error`
and leave the decision open for explicit retry. Generic acceptance never executes actions.

Setting changes follow the same pattern. `host set`, `config set`, `config unset`, `models use`,
`models ctx`, `tiers set`, `tiers rm`, `tiers role` and a `framework settings` write made by a unit, on a non-controller host or through a delegated
call are never applied directly: the controller validates the change, records a decision with
`action:{kind:"settings.change",summary}` (the exact command) and returns
`{proposed:true,change,decision,hint}`; with `--dry-run` it returns
`{proposed:false,would_propose:true,change}`. The command is shell-quoted with control and
bidi characters escaped, and `action.runs` names the host whose launched programs change
(`extra_path`, `python`, `framework_overrides`). Each proposer has its own open-proposal cap.
Only `answer ID --accept --operator` on the controller, or a delegated operator answer
forwarded to it, applies the change. The decision is marked applying before the write, so a
crash mid-apply never leaves a rejectable decision; accepting again resumes it. The approval
pushes `host.json` and answers `Applied: <command>`, or names the hosts whose push is
pending, and returns `{pushed,pending}`; retrying with the same request key returns the same
result. Any other answer changes nothing, and a change that fails validation leaves the
decision open. Permission modes and provider settings cannot be proposed.
The approval pushes with the controller service's own identity, including when the operator's
answer was delegated. It waits up to five seconds, and a host that did not confirm in that time, or
whose push failed or could not be recorded, stays pending without affecting the others. Any other
delegated configuration change saves on the controller without pushing: it returns `partial` with
those hosts in `stale`, and the controller's retry delivers them. Read-only callers cannot approve.


### Accounts (`accounts ls`)

`accounts ls [--host ID] [--refresh]` returns `{accounts:[...],complete}`. Rows contain `id`
(`runtime:name`), `runtime`, `name`, nullable `home`, `default`, nullable `signed_in`, `email` and
`plan`, `windows[]` and nullable `exhausted_until`. Window rows contain `id` (a short span such as
`5h` or `7d`), nullable `used_percent`, `resets_at`, `window_minutes` and `observed_at`, plus
`state` (`fresh|stale|unknown|reset_passed`). All times are epoch seconds. Stale means observed
more than 15 minutes ago or over a minute in the future. A window past its reset reports zero
percent and a null `resets_at`.

`accounts ls [--refresh] --host all` returns `data.hosts[]` with `{host,accounts,complete}`
per inventory host. Each host reads identity, email and plan as it does for a single-host
listing. The account home stays on the host and `home` is null.
`accounts add RUNTIME NAME --host all` returns `{host,account}` per host with the account
id. A matching named account succeeds unchanged. Single-host creation still rejects duplicates.

These commands, account sign-out and both structured sign-in commands share a fan-out error format.
Each failed host has a `{host,reachable,error}` row. A `timeout` row has `reachable: true`;
only `unreachable` denotes a transport failure. Exit 8 (`partial`) preserves the
successful rows and indexes failures by host id in `error.details.hosts`. The two reads
bound each host to eight seconds, including the local host. Each fan-out status probe
has six seconds including any help command. A timeout leaves that account's login
state unknown and preserves the other rows.

`signed_in` is true or false only when the runtime itself reported it. Null means unknown: the
runtime has no status command, or the command failed, timed out or answered in another
form. Clients must not show null as signed out. Claude is read from `claude auth status --json`,
which exits 1 when it reports `loggedIn: false`, and Codex from its own login file or
`codex login status`. Antigravity uses `agy login --status` when supported.

These commands run for a read and with the launch catalog refresh about every nine minutes; the
service adds no other schedule. An `accounts ls` answer is kept for 60 seconds. `logged_in` in
`runtimes ls` and `models ls` is kept for up to 10 minutes. A signed-out answer is read again after
10 seconds in all three, so a new sign-in shows quickly. `accounts ls --refresh` and
`models ls --refresh` always read again. Launch options never run a command and show a saved
signed-out answer for at most 20 minutes, then unknown. An account read of the default
account updates only the saved `logged_in`, its `remedy` and the age of that answer. A repeated
signed-out answer renews that age. The saved version and install state keep the age of the probe that read them.

A move checks the implicit account with `runtimes sign-in-status RUNTIME --account default`
and takes the rest from `models ls`. If an older host rejects the argument, the move retries
without it only for this account. On its own host the reading gets 10 seconds. Against another
host both share a 10-second limit and the reading gets at most 5 seconds. If the runtime is known to
be signed out, `session.dest_cli` fails, the source session is not stopped and the hint gives the
sign-in command. If the reading is late, fails or gives no answer, the state is unknown, which is a
warning; a saved signed-in answer is not used in its place. `move check --to all` allows 5 seconds
for each host, so it uses the kept answer unless `--fresh` is given. A unit that stays on its host
under a named account is judged by that account alone, which is also read again. An account that is
no longer registered is unknown.

If the resumed session shows a sign-in screen, the move rolls back at once, and the reason is in the
move's `error` and in the `move_rolled_back` message. Only the complete sign-in menus of Claude
("Select login method:") and Codex ("Choose how you want to use Codex.") count, and only while
nothing follows them on the screen. An old sign-in error above an open input box is conversation
text and does not block a move. Claude shows its theme choice first on a host where it was never
set up, and an ordinary input box when it was set up and later signed out. Neither is a sign-in
screen, so only the check before the move can catch those two.

`complete` is false when the store was too busy to return a session's current usage or could not
return retained readings in time. The command still succeeds with the rows it has. Missing windows then
mean not read rather than no reading, so clients keep the windows they already show and do not count
the read as fresh. For a window in both, the later `observed_at` wins unless the kept window has reset.
The limit is the latest unexpired reset among the resulting full windows and any limit that no window
in its own read explains. An absent `complete` means true.

### Usage (`usage`, optional `status.hosts[].usage`)

`usage [--host ID|all]` returns
`{hosts:[{id,accounts,units,tokens,token_kinds,requests,cold_requests,tokens_complete,scope,observed_at}]}`.
Scope is `retained_sessions`. Account rows contain `runtime`, nullable `account`, `plan`,
`observed_at`, `source` and `windows[]`. Window rows contain `id`, nullable `used_percent`,
`reported_used_percent`, `window_minutes`, `resets_at`, `observed_at`, plus `freshness`
(`fresh|stale|unknown`) and `state` (`fresh|stale|unknown|reset_passed`). All times are epoch
seconds. Stale means older than 15 minutes or over a minute in the future. Reset-passed
percentages become null, with the original in `reported_used_percent`. Never sum limit
percentages across hosts: accounts can share quota. Unknown identity stays null.

Unit rows contain `unit`, `runtime`, `session_id`, nullable `tokens`, `observed_at`. Tokens sum
known distinct retained runtime/session pairs; incomplete totals are flagged. Moved-away
history is excluded. Session totals include earlier resumed/moved work, so they are not billed
usage attributed to the collecting host. Purged, child and unrecorded one-shot sessions are
outside this scope. Neither token totals nor context usage estimates plan utilization.

Under an indexing backlog, usage prioritizes sessions currently bound to open units. History
prioritizes the newest returned records, including named reads. Priority work receives up to half
of the existing per-read byte allowance and time window; the retained backlog receives the remaining
allowance, advancing other sources in retained order before revisiting keys serviced by priority.
This also applies to history when every reference is prioritized. Unused priority bytes remain
available to the backlog. Checkpoints preserve progress across reads, including when current
sessions keep growing. Priority applies to distinct runtime/session pairs; both phases retain the
same first source reference for each pair. Totals stay unknown until a source is complete. Public
row ordering, search indexing and read limits are unchanged.

Unit and host rows also split `tokens` by kind, because prices differ by kind. `token_kinds` holds
`input` (fresh, uncached), `cache_write`, `cache_read` and `output`, which add up to `tokens` when
the runtime reports a split. `cache_write_5m` and `cache_write_1h` divide `cache_write` by lifetime,
and `reasoning` is the part of `output` spent on reasoning; do not add these three again. `requests`
counts model requests. `cold_requests` counts those that wrote more tokens to the cache than they
read from it. A value the runtime does not report is absent, not zero, and so is the whole split
while `tokens` is null. A host value sums the sessions that report it. Airship holds no prices;
readers apply their own.

A runtime that reports only a running session total has a request counted each time that total grows.
The split lives in the derived session index, which has no numbered migrations. An upgrade that
changes what the index extracts rereads each transcript, within the usual limits for one read, so
totals can be partial until that finishes. Text output prints a total line per host, then one compact
line per account with its id and each limit window's id, used percentage, reset date and time in UTC
and state, followed by one line per unit summing its sessions. Missing percentages and reset times
are shown as `unknown`; stale windows are marked even when their state is `reset_passed`.

Unavailable local data stays null. `--host all` retains successful host rows on exit 8,
with failed-host errors in `error.details.hosts`. See `airship schema usage` and CLI §11.

Claude plan windows may originate from `local_statusline`: managed sessions install a per-unit
statusline wrapper, which stores only numeric quota observations and an explicit plan label
when present. User statusline stdin/output and display options are preserved. Raw payloads,
token counters and credentials are never persisted by the collector. Unknown account identity
stays null; snapshots use latest observation per account/window, never summed percentages.
New/restarted units receive the wrapper; older sessions remain unchanged until restarted.

### Account sign-out

`accounts sign-out ID [--force] [--host ID|all]` requires a writable external operator.
It returns `{hosts:[{host,runtime,account,state,native_exit}]}` (schema `sign-out`).
Unknown accounts return `unknown_account`. A missing executable returns
`runtime_not_installed` with state `not_installed`.

Airship runs the native logout (`claude auth logout`, `codex logout`, `agy logout`)
with the same account home and native store selection as sign-in. Named Antigravity
accounts put `--gemini_dir=HOME` before `logout`. Only the native command touches
its store. Airship reads no credential, records no credential path and deletes no
file. Logout has a five-second deadline and a 64 KiB output bound. A fresh native
status follows. During fan-out its six-second limit includes any help command.

Only a verified signed-out status succeeds, including an already signed-out account.
When status reports `signed_out` but `native_exit` is anything except `success`,
the state stays `signed_out` and the envelope carries a `native_sign_out_failed`
warning naming the host and account. A locked credential store can hide a login
that the native command failed to remove.

A still-signed-in account returns `sign_out_failed`
(refused). An unverified status returns `sign_out_unconfirmed` (not_ready) and state
`unknown`. Airship discards native output. `native_exit` reports only `success`,
`failure`, `timed_out`, `signalled`, `not_installed` or `unavailable`. Failures retain
their result in `data`.

Live or starting units using the account, including a sign-in terminal, cause
`busy` with their names in `error.details.units`. An active structured sign-in
also causes `busy`. Stopped units do not block sign-out. With `--force`, Airship
cancels the structured attempt and stops the sign-in terminal before running
logout. It waits up to eight seconds for a running sign-in worker to finish.
If Airship cannot confirm cancellation, it returns `sign_in_changed` without
running logout. Retrying requires a new request key. Other units keep running.

The host checks unit use and reserves the account under the unit gate, then
releases the gate before cancellation, logout and verification. Until sign-out
finishes, starts, restarts, move arrivals, switches into the account, new sign-ins,
concurrent sign-outs and removal of that account return `busy`. Other accounts
remain available.

With `--host all`, each host has 30 seconds, including the local unit gate wait.
The client waits up to 120 seconds for the reply. A stalled local or connected
host reports `timeout`. An unreachable host reports `unreachable`. Exit 8
(`partial`) preserves the other results and indexes failures in `error.details.hosts`.
Each failed row includes `{host,reachable,error}` and retains any native result.

Airship never retries sign-out automatically. A durable reservation prevents replay
of an uncertain native effect for the same request key. A completed request returns
its recorded result. Completion remains auditable if the key expires or policy
changes during the native command. Each completed request writes exactly one
`runtime.sign_out` event containing only `{runtime,account,state}`, atomically
with its recorded result.

## 10. Runtime sign-in

`runtimes sign-in RUNTIME [--account NAME] [--host ID]` starts a detached native login.
`runtimes sign-in-status RUNTIME [--account NAME] [--host ID]` reads the account's fresh
native login state and current attempt. Both commands select the host's default account for
the runtime when `--account` is omitted. The `sign-in` schema includes the resolved account
id and the email reported by the status probe, or null if unavailable.

Both commands accept `--host all` and return `data.hosts[]`. Each successful row adds
`host` to the single-host result. Each host resolves its own default. A missing named
account gives a per-host `unknown_account` error. Fan-out sign-in probes each host
before starting a login. It returns a live attempt when present. A new attempt
requires a confirmed signed-out reading. A signed-in host reports `signed_in`,
an absent runtime reports `not_installed` and an inconclusive probe starts nothing.
With no active attempt, an inconclusive sign-in write reports `state: unknown`.
Only `attempt_state` reports the previous outcome.
Fan-out sign-in starts have a 20-second deadline per host, including the local host,
covering the six-second status probe and native login startup. The client waits
45 seconds so completed rows, including started attempts, survive a stalled host.
Forwarded requests keep the 30-second budget for compatibility with older peers.
A timed-out host may have started an attempt. If the local start is dropped by the
deadline while its attempt is being recorded, it can leave a `starting` attempt
with no sign-in process. This attempt is reported as `failed` after about 30 seconds.
A repeat returns a live attempt and never starts a second sign-in beside it; a new
attempt requires a confirmed signed-out reading. Single-host timeouts are unchanged.
A single host still allows a fresh sign-in on an authorized account. Attempts started
together have distinct host-specific ids.
`--attempt`, `--code` and `--cancel` require one host. With `--host all` they fail
with `bad_args` before dispatch.

```json
{"runtime":"codex","account":"codex:default","email":null,
 "installed":true,"logged_in":null,"state":"waiting",
 "attempt":"<attempt-id>","attempt_state":"waiting","expires_at":1794000000,
 "url":"https://auth.openai.com/codex/device","device_code":"ABCD-EFGH",
 "manual_code":false,"input_required":false}
```

States are `signed_out`, `unknown`, `not_installed`, `starting`, `waiting`, `cancelling`,
`signed_in`, `failed`, `expired`, `cancelled`. The independent `attempt_state` is null
without an attempt. Otherwise it is `starting`, `waiting`, `cancelling`, `cancelled`,
`expired`, `failed` or `signed_in`. An expired reauthorization can leave `state` at
`signed_in` while `attempt_state` is `expired`. The `runtime.sign_in` event payload
contains only `runtime`, `account` (the resolved id) and the attempt's `state`.
All fields remain optional to consumers.
`logged_in` is a boolean or null (unknown/active). `manual_code` means the browser may
return a code to submit. Send it with `runtimes sign-in RUNTIME --attempt ID --code CODE`;
`--attempt ID --cancel` cancels. Both require the current id and account. Return codes travel directly
to native stdin through a private pipe and are never stored or logged. Repeated starts
rejoin an active attempt. Hosts are addressed individually through the existing transport;
no browser callback or credential is forwarded between hosts. Native success also requires
a successful native status check. Attempts expire after 10 minutes. Only the live
worker keeps the authorization URL and device code in memory. They disappear on
completion or service restart. A cancelled flow does not log out a previously authorized account.

Attempts are independent. Include `--account NAME` on each command to keep using the same account
if the host default changes. An inconclusive probe reports `unknown` even after a successful login.
The implicit `runtime:default` account retains the original runtime storage key. Named
accounts use their full id. Up to four login helpers run separately from status probes
so waiting for browser input cannot consume all probe capacity.

Antigravity advertises `--status` and `--no-browser` independently in `agy login --help`.
A missing status flag leaves sign-in unknown. A missing browser flag returns
`sign_in_unsupported` so clients can open `accounts sign-in RUNTIME:NAME` in a managed pane.
The native process reads the code without a terminal. Cancellation closes its input.
Airship accepts only `https://accounts.google.com/o/oauth2/auth`
with a code response and the `https://antigravity.google/oauth-callback` redirect.

An unknown account returns `unknown_account` (not_found, exit 4). Stale attempts and input
before the prompt return `sign_in_changed` (not_ready, exit 5). A CLI that lacks this flow
returns `sign_in_unsupported` (refused, exit 6). Existing `runtime_not_installed` (exit 4),
`invalid_value` and `bad_args` (exit 2) and `unreachable` (exit 7) apply. Responses exclude
tokens, API keys, raw native output and credential paths.

## 11. Custom providers

Provider commands use the `providers` schema. `providers ls` returns
`{providers:[{id,name,base_url,wire_api,headers,key_present,models:[]}]}`. Each model
has `{id,label,provider,provider_name,sources}`. Sources include `provider` plus
`manual` or `fetched`; runtime rosters include these entries only for capable
adapters. Model identity is the `(provider,id)` pair, with null provider meaning
the runtime's own provider. `providers add` accepts at most 50 manual model IDs.
Existing configs with up to 4096 manual IDs still load, and rosters use the first
50 manual IDs even without a successful model-list probe. Runtime rosters merge
manual IDs with the cache for the current endpoint, deduplicate by provider and ID,
and include at most 4096 custom entries. Roster reads do not probe endpoints or
validate credentials. Inherited percentage limits for custom models are resolved
when the context window is known. Launch agents include optional
`default_provider` alongside `default_model`. Selecting
`models use RUNTIME default --provider ''` clears both
overrides so the model and provider inherit together. For a running unit,
`set UNIT --model MODEL --provider ID` queues a model and provider change.
`--provider ''` selects the runtime's native provider. Omit `--provider` to retain
the unit's current or pending provider. Unit, history and model-resolution objects
add optional `provider`.
`providers models ID [--refresh]` returns `{id,models:[]}`;
`providers test ID` returns `{id,connected:true,model_count}` after one GET models
request (`{base}/models` for Responses, `{base}/v1/models` for Anthropic with
`Authorization: Bearer` and `anthropic-version: 2023-06-01`).
`providers add` returns `{provider,host}`, `rm` returns `{removed}`, and `key`
returns `{id,key_present}`. Keys never occur in these outputs.

Provider metadata is controller-authored and pushed through the existing config
transport. Keys are host-local and can only be written on stdin through `providers
add --stdin` or `providers key --stdin`; the latter forwards stdin over the existing
transport. `move check` includes `session.provider`, with a fail and exact remedy
when the destination lacks metadata/key or points at a different endpoint. It is
not leavable. `wire_api=responses` selects Codex; `wire_api=anthropic` selects
Claude. Mismatched pairs return `provider_unsupported` and require a compatible
gateway such as LiteLLM/OpenRouter. New `chat` providers are rejected with a
Responses-compatible gateway remedy; saved Chat providers remain readable but
cannot launch. New or edited base URLs require HTTPS except HTTP to localhost or
a loopback IP. Saved HTTP endpoints remain loadable; launch and probes refuse
non-loopback HTTP with an HTTPS gateway or loopback proxy remedy. URLs must not
contain query strings, fragments or credentials.

Each runtime adapter owns its endpoint binding, key environment variable,
competing selectors to blank and models path. Codex retains `env_key` indirection
and binds the saved argv's provider base URL. Claude binds `ANTHROPIC_BASE_URL`,
requires an explicit model and sets `ANTHROPIC_MODEL`, `ANTHROPIC_DEFAULT_HAIKU_MODEL`,
`ANTHROPIC_SMALL_FAST_MODEL`, `ANTHROPIC_DEFAULT_SONNET_MODEL`, `ANTHROPIC_DEFAULT_OPUS_MODEL`
and `CLAUDE_CODE_SUBAGENT_MODEL` to that model. Nonsecret headers become newline-separated
`Name: Value` entries in `ANTHROPIC_CUSTOM_HEADERS`. Its key is delivered only at
execution as `ANTHROPIC_AUTH_TOKEN`; `ANTHROPIC_API_KEY`, `CLAUDE_CODE_OAUTH_TOKEN`,
`CLAUDE_CODE_USE_BEDROCK`, `CLAUDE_CODE_USE_VERTEX` and `CLAUDE_CODE_USE_FOUNDRY` are explicitly empty.
The private execution permit supplies the adapter's key variable and authoritative
nonsecret environment, so inherited endpoint/authentication selectors cannot
redirect the key. No key value is saved in launch metadata or argv. Restart the
Airship service after upgrading so private execution permits use the matching IPC shape.

`_provider-exec` is bound to the current unit and saved launch generation, provider and exact runtime argv. `--key STEP` selects an unfinished runner step. Mismatches return `provider_unavailable` before credential lookup. `providers key --stdin --dry-run` neither reads stdin nor sends a key to a remote host.

## Unit command completion

Clients read `unit-commands <target> --json` on demand. The `unit-commands` schema describes
names, hints, sources, groups, behavior and native invocations. Replace only the completed slash
command prefix with `invocation`, retaining the argument suffix exactly, before ordinary `send`.
Discovery marks native session changes rejected by Send as `unsupported`. Chat leaves the draft
intact and displays instructions for manual entry in Terminal. For `terminal` commands, call
`send --draft --text` through the same ready gate. Switch to Terminal only after confirmed
placement in the still-selected conversation. A rejected placement restores the original draft
if the composer is still empty. The user submits in the TUI. Never submit a second Return to
confirm a picker command.

For a screen permission prompt, Chat requires a complete command and confirmation question
directly above the active menu. A Shell or Bash command heading or a compact `Run …` request
with `Allow this command?` marks the start. Earlier output is outside the fingerprint and
truncation checks. Screen capture joins only soft wraps identified by the terminal. A missing
command, an extra command line, an unrecognized layout, apparent truncation, or a request
outside the 4,000-character review tail leaves the prompt blocked with empty options.
Open Terminal to review and answer it there.

The fingerprint covers the full request, including line breaks, and the ordered choices.
Moving the selection or reflowing a soft wrap preserves it. Two requests can share a short
card title. When the fingerprint changes, clients replace the card and its terminal output
and require a fresh choice.

Dialog choices use adapter navigation and a single Enter, with a fresh fingerprint check before
each key. A pane/session-scoped receipt makes a retry after confirmed closure succeed without
input. `dialog_closed` means another actor closed it before this choice could be confirmed;
`dialog_changed` means another dialog is live; `dialog_unanswerable` requires Terminal;
`dialog_unconfirmed` requires observation, without automatic input retry. All are `not_ready` (5).

An answer to a startup dialog holds queued messages until it is confirmed, for at most 10 seconds. A startup dialog
is a trust prompt, or any dialog shown before this launch, new or resumed, has taken a message. A launch prompt and
text typed in Terminal count as messages once the session is known. The answer is confirmed
when two looks in a row show that dialog closed or the same other one in its place, even if the session starts in
between; the command waits up to 8 seconds for this. After 10 seconds a dialog that is still open accepts a new answer,
also when an arrow key was lost. The new answer replaces the uncertain one, so repeating it after it worked succeeds.
If the dialog changed before Enter was sent, the answer is not submitted, the hold ends at once and the command
returns `dialog_changed` with `details.outcome:"not_attempted"`.
Clients clear matching cards immediately on success or observed closure and reconcile with full
status frames; notification history is not the source of a live card.

### Conversation drafts, interruption and queue

Draft text, slash-popup selection/dismissal and failed-send recovery are local app preferences,
keyed by stable host/unit identity with the latest session id recorded. A refresh or new session
inherits that unit's unsent draft; successful send/queue/draft-to-Terminal clears only the sent
text for that target, including when completion arrives after switching units.

`interrupt TARGET` is a host-forwarded write through the runtime adapter. Its data is
`{unit, result:"interrupted"|"not_working"}`. It holds the input claim and waits up to 10 seconds
for the same live session to leave working. Unsupported: `interrupt_unsupported` (refused).
Unsettled: `interrupt_timeout` (not_ready); moves and refreshes refuse normally. No lifecycle
change or transcript reset occurs. `unit.interrupt_supported` advertises the adapter capability.
Chat shows either result as temporary feedback for the transcript revision at request time.
Transcript updates retire that feedback even if they arrive before the command reply. Only the
runtime supplies persistent interruption notices.

`send` to a lane that has a runner is refused with `lane_cannot_receive`, with or without `--queue`, and queues
nothing. Queued messages are typed into the input box of an interactive session. A runner lane has none: its pane
runs the runner, each step is a separate headless turn that gets its whole prompt at launch, and the Stop hook
carries only decision answers. This covers every role with a `run` entry and every `lane run` command, in any
phase. The hint names the nearest owner that reads messages, also in `details.owner` (null when there is none).
A lane started without a runner is an interactive session, reads its queue and still accepts `send`. The refusal is
in the service, so every client gets it. `pr-feedback` findings for a runner lane go to its owner once it stops.

A queued `send --queue` returns `{unit,result:"queued",message_id,status:"pending",revision,reason}`.
`queue ls TARGET` and `unit.queue` return `{revision,messages,waiting?}` (the command also includes `unit`).
Unit rows in `ls`, `show` and `status` carry only messages that are still waiting: `pending`, `delivering` and
`delivery_unknown`. `queue ls` also returns recent delivered rows, so a client that tracks a message reads it there
once the message leaves the row. The Mac app does this for its own messages.
Each message has `{id,text,status,created?,delivered_at?,session_id?,tick?}`. Status is `pending`,
`delivering`, `delivered` or `delivery_unknown`; at most 20 pending/active, 20 uncertain,
and 20 recent delivered rows. Active input remains `delivering` through the five-second
receipt observation window after submit. A matching native user message after the send offset,
or the runtime's completed-user-message event, confirms delivery. Unknown record kinds and
metadata are skipped; known injected instructions and environment context are excluded.
Receipt reads are bounded and resume from their saved position. When the reader learns a new record shape, it
reads unconfirmed messages again from their send offset.

Claude may record a message, or parts of it, inside `<pasted_content>` tags. The receipt compares the text without
the tags; every character except whitespace must match. Other input before or after does not end the check, so a
`delivery_unknown` message becomes `delivered` once its record is found, and is never sent again. A message that was
pasted but that Airship did not submit is confirmed only from a record tagged as pasted, because a person can type
the same words, and never while a later send of the same text could own that record. A person who pastes exactly the
same text also confirms it, because Claude records both pastes the same way.

When the same text was sent more than once, a record belongs to the newest send before it. An older send never takes
it, even when that send already has its receipt, and stays `delivery_unknown`. After an upgrade or a long gap, each
check reads at most one long page of a session's transcript, newest message first. Reading on does not replace the
reason shown on a message that is still unconfirmed.

Messages from the operator and other units are delivered during a turn when the runtime can prove receipt:

- Claude: Return submits. A `queued_command` transcript attachment is the receipt; `enqueue` only means held.
- Codex: Return steers the turn; Tab would hold it unrecorded. The native user message is the receipt.
- Antigravity: cannot prove receipt, so messages wait for idle.

The live screen must show a running turn and an empty input box, with no dialog or compaction. Messages go
one at a time, in order. One the runtime holds stays `delivering` until its receipt, also across a service
restart. If the turn has been over for 10 seconds without one, or the conversation ended, it becomes
`delivery_unknown` and is never retyped. Text an interrupt put back in the box is left for a person.
Text starting with `/` or `!`, and `--draft`, wait for idle and hold later messages. Decision answers keep
their Stop hook path. Scheduler messages (`tick`) wait for idle but let others pass during a turn, and a new
one replaces a pending one from the same check, PR and kind.

`queue.waiting` is `{code,text,fault}` whenever a message is undelivered, or an idle session has
unsubmitted text in its input box, even with no messages (`draft_in_input`). `code` ∈ `delivering busy
draft_in_input dialog_open compacting starting limit refreshing unit_moving not_running not_ready
message_error ready stalled`. `stalled` sets `fault` after a minute idle with a deliverable message, which
then carries error `delivery_stalled`; delivery keeps being tried.

Expiry or an input failure publishes `delivery_unknown`, which by itself never blocks later
messages or model/effort changes. Text left in the input box does: nothing is pasted onto it.
A box that scrolls names its hidden rows on the top border (`↑ 2 more`), which can also carry the
session's name. Airship matches the visible rows with the end of the message and submits it. A
scrolled box always counts as occupied, and a screen with no recognizable input box as not ready.
When the box provably holds only one unconfirmed message that was never submitted, Airship presses
Return once to complete it. The proof needs a readable transcript with no user message since the
paste, so text left before a conversation's first turn, when there may be no transcript, is held.
This happens without waiting for another message. Airship never clears the box, and any other text (a person's draft, a collapsed paste, unaccounted
hidden rows) stays put. Once the earlier input is no longer `delivering`, the hold reports
`blocked.kind: "input_held"`; its text does not guess who wrote what is in the box. An unconfirmed
message holds only until a later message is delivered, since that needed an empty box.
A hold needs a screen read made after the latest submitted message was confirmed. If that read still
shows the message itself, the hold waits up to 10 seconds for the turn to start, then is reported.
A runtime hook keeps the last draft read for the same launch and session; only a screen read or a
submitted prompt replaces it. The notice never decides delivery, which reads the live screen first.
A runtime's suggested prompt counts as empty.
Airship continues checking for evidence, including after restart and after another send, and changes the entry to `delivered` when it arrives. Unknown input is never replayed.
The error describes the uncertainty in plain words and retains the underlying reason in details.
Old parser failures marked closed can recover when their original transcript supplies evidence.

`queue cancel TARGET ID --revision N`, `queue edit TARGET ID --revision N --text T` and
`queue reorder TARGET ID... --revision N` return the updated snapshot. Cancel removes a pending
message or dismisses an uncertain entry without asserting that it was never sent. Dismissal stops
receipt checking for that entry. Reorder requires every pending id exactly once and ignores uncertain
rows. Stale snapshots fail `queue_changed`; active/delivered entries fail `queue_delivering` when
edited/cancelled. Uncertain entries cannot be edited. Reordering refuses active input.
Missing ids fail `queue_message_not_found`. All mutations recheck under the unit-state lock.
Dry runs validate without writing. Pending messages remain FIFO; decision answers keep priority.
Delivered messages leave the app queue immediately. Uncertain cards offer one Dismiss action.
Schemas: `send`, `interrupt`, `queue`; ordinary envelope/forwarding rules apply.

Delivered queue ids acknowledged in the native transcript are retained in the conversation’s local
preferences, so paging, bounded history eviction and relaunch do not resurface delivered queue rows.

### Send attachments

`send --attach PATH` (repeatable) accepts local regular files for a unit on the invoking host.
`--attach-range PATH:START:END` requests an inclusive text range. Remote local-path attachments,
including dry runs, refuse with `attachment_upload_failed` before file inspection or acceptance.
Both the origin and authenticated destination enforce this boundary. Retain the draft and upload
explicitly before using `--attachment JSON` with a staged destination descriptor, revalidated on
that host. `--file` still reads message text.
Limits: 10 files, 20 MiB each, 50 MiB total; directories and unknown binary types refuse.

Optional `send.data.attachments[]`, queue `messages[].attachments[]` and native user transcript
`events[].attachments[]` share `{name,host_path,size,kind:"file|image",host,delivery:"host_reference",
sha256,line_start?,line_end?}`. Receipts attach metadata only to an exact native user message;
no extra transcript event is inserted. Reference delivery asks the runtime to read the file on
its own host, with native permissions; it is distinct from direct multimodal image input.

`unit.attachment_support` reports `{files,images,delivery,max_file_bytes,max_total_bytes,max_count}`.
Runtime caps expose `file_references` / `image_references`, default false. Queued files are checked
for existence, type, size and digest before delivery; a failure leaves a pending row with optional
`error:{kind,code,message,hint,details}`. Edit/reorder preserve descriptors. Cancel and reattach to
replace a missing/changed file. Remote archives use bytes retained during inspection, without
reopening source paths. Send results and pending queue descriptors retain source paths; final
host validation copies the same bytes it hashes into a private delivery snapshot. Native references
and transcript receipts use that snapshot, so later source edits or replacements cannot change
what native file tools read. Snapshots use 0700 directories, read-only files and the existing
seven-day upload lifecycle. Local originals must remain available until delivery. Dry runs never
upload or create snapshots. Remote dry runs require staged destination descriptors. Descriptor fields are unchanged.

Error registry additions: usage `attachment_source_missing`, `attachment_type_unsupported`,
`attachment_range_invalid`, `attachment_changed`; refused `attachment_too_large`,
`attachment_upload_failed`, `attachments_unsupported`, `attachment_images_unsupported`.
All fields remain optional to readers.

### Conversation search and stable context anchors

`search QUERY [UNIT] --host ID|all --limit 30 --before CURSOR --json` returns
`data:{results,complete,before,cursor,warnings}`. Each hit carries `host`, `unit`, `runtime`,
`session_id`, `event_id`, `ts`, `snippet` and `ranges` (half-open Unicode-scalar pairs in the snippet).
Matching is literal, Unicode case-folded substring; results sort newest-first with stable anchor ties.
`complete:false` means an index pass needs continuation: keep querying with `before`; no ranked results
are returned until indexing finishes. Complete result pages pin indexed versions across appends;
`before:null` ends the snapshot. Keep query and scope unchanged. All-host errors use the usual partial
error envelope and retain successful results in `data`. See schema `search` and the [CLI reference](cli.md#search) for available controls.

Open a hit with `transcript UNIT --host ID --session SESSION_ID --around EVENT_ID --tail 40 --json`.
It returns the normal chronological transcript page, including a `before` cursor, with context around
the indexed event. Historical reads are read-only and never attach or resume the unit. The same
session selector works with `--full` and `--before`, including closed units. Full content belongs to
the indexed version; a new search refreshes it. Clients should display coverage warnings and indexing,
empty, loading and error states and keep the original anchor when changing selection asynchronously.

Decision native delivery persists `status:delivery_unknown`, `delivered:false` before input. Only confirmed submission becomes `answered`/delivered. Errors or process death leave uncertainty fenced; no send, hook, tick, inbox flush or re-answer can replay it. Gate failures before attempted input may safely return to pending. `answer` observes a total grace of up to 10 seconds from input, including the adapter wait. It returns success with `{decision, delivery:"sent"|"queued"|"poll"|"unconfirmed", reason}`. `unconfirmed` acknowledges a saved answer with attempted input, without asserting delivery or reporting failure. During grace `delivery_pending:true` means “Confirming answer…” and answering remains disabled. After grace `delivery_hint` says to check Terminal; optional `delivery_error` retains the cause. Attempt time/channel remain in `delivered_at`/`delivered_via`. Re-answer and `decisions get --wait` fail with exit 5 `decision_delivery_unknown` for remaining uncertainty. Read-only `decisions get` still returns it.

Both ticks, status, decision reads and submit hooks reconcile late confirmation without input against a saved host-local attempt. Runtime, pane/socket/process, launch/start and session must match. Exact submit-hook prompt text, an exact native transcript user event (whole batch text, timestamp no earlier than one second before input for native precision), or the adapter's existing submit signal confirms delivery. The generic signal is eligible only before another native input attempt supersedes it, and cannot borrow an unrelated hook prompt's timestamp. Exact transcript evidence remains eligible afterwards. Confirmation clears `delivery_hint`, `delivery_error` and `delivery_pending`, and removes the decision from `status.decisions[]`; clients remove the Check Terminal card on that frame. Legacy unknown records without attempt metadata require explicit resolution.

`decisions resolve <id> --operator` closes uncertainty as `resolved` with `resolved_at`, retains `delivered:false`, and sends no input. It is idempotent, audited, operator-only (`operator_only` for agents, `operator_flag_required` without the flag); other states fail `decision_not_unknown`. The output is `{decision}`. Resolved records never replay or re-open. `decisions ls --status delivery_unknown|resolved|answered|all` provides explicit filters; default open includes uncertain and moving records. Accept-all excludes uncertainty.

## Optional mobile HTTP transport

The operator starts `mobile serve --operator --https-origin URL [--port N] [--enable GROUP]...` on the
controller. It binds only to `127.0.0.1` (default port 8765), behind an operator-configured
trusted HTTPS reverse proxy, and never installs a service. The native client requires HTTPS,
rejects redirects, saves URL/token in Keychain and supports explicit disconnect. Foreground
reads and an optional status-only NDJSON stream; no terminal or host administration.

Every request requires `Authorization: Bearer <token>`. The token is generated in
`$AIRSHIP_HOME/mobile.token`, mode 0600, and never printed or logged. The configured HTTPS
authority and exact loopback upstream authorities are the only accepted Host values. Any
Origin or browser fetch metadata is refused; there is no CORS. See [foreground setup and
limits](mobile.md). Request schemas: `airship schema mobile`.

| HTTP request | CLI contract |
|---|---|
| `GET /v1/status` | `status --host all` |
| `GET /v1/status/stream` | Full `status --host all` envelopes as NDJSON, at most once per second |
| `GET /v1/decisions` | `decisions ls --host all` |
| `GET /v1/peek?target=host%3Aunit` | `peek host:unit --lines 100` |
| `POST /v1/send` with `{"target":"host:unit","text":"..."}` | `send host:unit --queue --text=...` |
| `POST /v1/answer` with `{"host":"host-id","id":"decision-id","text":"..."}` | `answer decision-id --host host-id --operator --text=...` |

The stream carries only complete status envelopes, validates the current token before each
frame and closes on credential removal/replacement, shutdown or stalled output. It never
replays mutations. Each read uses the foreground bridge's freshly authenticated private IPC
connection; the token never constructs a local operator identity.

The HTTP status envelope and each stream frame add a top-level `mobile_capabilities`
array of enabled, implemented [feature groups](mobile.md#operator-authority-and-feature-groups).
Absent or empty means only the six default paths above. Other transports omit this field.
The `transcript` group enables [one bounded transcript read](mobile.md#transcript-pages)
at `GET /v1/transcript` with a qualified target and optional page or event selector.
The `dialog-read` and `dialog-reply` groups separately enable [managed dialog review](mobile.md#managed-dialogs)
at `GET /v1/dialog` and `POST /v1/dialog/reply`. Both use `dialog` with a qualified stable
unit ID. The catalog guard `--review read` projects supported options. For replies,
`--review permission|question` requires the current kind alongside `--operator`,
`--fingerprint` and `--choose`. Services without the guard reject the invocation.
Responses reuse the `airship/v1` envelope and existing command data shapes without remapping.
A completed CLI operation uses HTTP 200, including `ok:false` and partial results.
Bridge errors also have envelopes, with a suitable HTTP 4xx or 502.
`command` names the existing CLI operation; errors before route validation use `mobile serve`.
No token/header/body is reflected in bridge errors.

Send and answer text pass to the CLI unchanged; its existing validation applies. The current
`answer --text` contract strips trailing whitespace at storage time. Recommendations and
options use their text through the answer route, never an index or accept-all.
Only qualified unit targets are allowed. No extra query fields,
JSON keys, duplicate keys, arbitrary argv or alternate flags are accepted.

A request executes at most once. Neither bridge nor client retries or replays writes. A lost
connection or `mobile_outcome_unknown` (kind `unreachable`, details
`{"outcome":"unknown","retry":false}`) can follow an applied send, answer or dialog choice. Inspect current
status/decisions before a new deliberate operator action. The CLI exit-code retry guidance
elsewhere in this document does not authorize automatic mobile write retries.

## Native service and operation compatibility

Public envelopes/JSONL stay `airship/v1`, including full-host status frames, stdin refresh,
status EOF ignored, transcript follow clean EOF/broken-output exit and fan-out partial data.
Internal cursor/snapshot/request framing is never substituted for public event lines.
Every new mutation invocation generates a request key with 128 random bits and Unix issue time;
requests bind Hello generation, and accepted recovery retains its original identity/principal. Never automatically retry uncertain input.
`operation show <operation_id> [--operator]` and
`operation ls [--state unknown|running|all] [--unit NAME] [--operator]` are agent-safe scoped reads,
not resend/resume/cancel authority. Verified external --operator may inspect any host operation;
managed units only their same unit ID across launches; other verified external callers only
external-principal host operations. Callback helpers do not gain operation inspection. `operation_outcome_unknown` includes operation ID, request key and that
inspection hint. A broken channel can follow committed effects; exit 7 does not prove no change.

Additive registry entries (exit meanings unchanged): not_found `operation_not_found`;
unreachable `service_unavailable`, `operation_outcome_unknown`; refused `caller_unverified`,
`delegation_invalid`, `idempotency_conflict`, `migration_required`, `migration_blocked`,
`store_version`, `hook_interpreter_missing`, `content_too_large`; not_ready `service_stopping`, `queue_full`,
`cursor_expired`, `resync_required`, `store_busy`. The complete registry remains cli.md §3.2.
`service run|status|stop` and `migrate check|status|apply|abort` are catalogued in cli.md §5;
ordinary reads never install/start a service. `init --no-scheduler` prevents native registration.

Hook response delivery intentionally tightens the legacy loss window: persist attempt intent
before native stdout; CLI death, partial write or disconnect leaves DeliveryUnknown fenced
against hook and terminal replay. Lifecycle hooks still exit 0 with native empty response on
service outage. StatusLine always chains user-command byte-identical stdin/stdout/stderr/exit,
without an added user-command timeout, regardless of collection failure or malformed input.

Migration is offline only: no live legacy runtime/writer, tick entry/helper, active move or
uncertain delivery. Stop units without deleting them; restart after Rust acceptance on the same
native session IDs. Backup restore is allowed only before the enabling transaction; afterward
preserve the new DB/WAL and repair forward. No production legacy fallback or live-preserving cutover.

Before external effects the service emits Accepted with operation ID; CLI preserves it in stderr
text and subsequent non-success details.operation_id/details.inspect with exact command
`airship operation show <id>`. operation ls provides discovery if the ID itself was lost.
Keys expire after 24 h or when >5 min future-skewed: idempotency_conflict/key_expired; generation
mismatch is idempotency_conflict/generation. Effective time uses committed service clock_floor,
never client times; wall-clock rollback cannot revalidate a pruned key. Results retain 7 days,
tombstones 8 days; unknown/unresolved never prune. New ordinary mutations stop at 180,000 of
200,000 operation rows, reserving 10% for lookup/cancel/recovery, with store_busy remedy.

A service shares eight slots across inbound and outbound peer channels. The listener
reserves a slot before the handshake and closes the stream if all slots are taken.
A close during TLS or either hello is reported as `unreachable`, with a hint that the
peer may have no free channel slot. Certificate refusals retain their trust and retry
rules. Opening a channel never displaces an existing one.

When both hosts negotiate `channel-liveness-v1`, the server probes multiplexed channels
after 60 seconds without an inbound byte. A reply being written delays the probe until
the writer is free. The server then allows 10 seconds to write and flush one `ping`.
After the flush, the server waits 45 seconds for an inbound byte. This covers the
30 seconds a sender can spend waiting for a transfer slot while holding the sending
lock, plus 15 seconds for an answer. The client keeps reading and dispatching replies
while it waits for the lock, then has 10 seconds to write and flush a `pong`. Any
inbound byte, including part of a request, restarts the idle minute. A failed probe
closes the channel and releases its slot without waiting for the local relay process
to notice the end of its stream. If transfer admission itself times out during a
multiplexed request send, the client closes the channel and reports
`operation_outcome_unknown`.

After a host wakes, dead channels left by a restarted peer can keep that peer out for
up to about 105 seconds when the server is reading, reply writes are unblocked and the
ping flushes promptly. When all eight requests on a channel are in flight, the server
pauses reading and probing until one finishes. Those requests have their own deadlines.
Without the capability, multiplexed channels receive no probes and have no idle limit.
Plain channels retain their 30-second request read limit.

Bulk content has two active transfer slots per process, shared by local IPC and authenticated
channels. Up to 16 callers may wait for a slot; excess callers receive a capacity error.
Waiting uses semaphore notification, lasts at most 30 seconds, and counts toward the caller's
existing frame or request deadline. Cancellation and timeout release admission and any acquired
slot. Receiving reserves retained bytes only after acquiring a transfer slot. Byte-budget
exhaustion still fails immediately. Storage IO summaries retain allowlisted typed bulk cause codes
(`bulk_transfer_capacity`, `bulk_capacity`, `content_too_large`, `bulk_invalid`, `bulk_json`,
`bulk_io`) and `deadline_exceeded` for elapsed async deadlines. Unknown IO errors retain only their
error kind; summaries never append arbitrary error text or paths.

An intentional public text ceiling is 16 MiB UTF-8 bytes per value; existing smaller field limits
remain. Above 512 KiB use hashed chunked bulk content rather than oversized control frames;
content_too_large refuses beyond the public ceiling before native input. A saved unit operation has a
lower limit of 1 MiB for the whole serialized request, including JSON escaping and metadata, so a start
prompt over it is refused with content_too_large and `details.limit`. An interactive runtime receives its
first prompt as a command argument, and the host's kernel limits those by platform. Before it records a
start or a dry run, the target service runs a harmless command whose arguments are filler with the same
byte lengths as those of the launch, so no prompt or environment value appears in it. The command also
carries 64 short filler arguments, 8 KiB in total, as headroom for a runtime wrapper that adds environment
entries or arguments before it runs the real program. The headroom raises only the total, never the length
of a launch argument. It is not a guarantee: a wrapper that adds more than that, joins arguments into a
longer one or lowers its own limits can still fail after the start is recorded. If the kernel
refuses them the start is refused with content_too_large, without `details.limit`, and the same
request id can be used again with a shorter prompt. Runner turns read their prompt from a file and are
not affected. A launch through a model provider has a fixed limit as well: the runtime command, before
Airship adds its own provider arguments, may have at most 4096 arguments and 512 KiB when encoded as a JSON
array, escaping included. Exceeding it is also content_too_large without `details.limit`, with a message
that names the provider limit instead of the host's. All these refusals carry a hint. The CLI reads `start --prompt-file`
on the calling host and names the file in that error. The service refuses a raw `prompt_file` on start
with invalid_value, because the path belongs to the calling host; `exec --prompt-file` is still read by
the service. Three consecutive
oversized snapshot resyncs end with not_ready/store_busy, hint `airship status --brief`;
no partial full-host frame or infinite retry. Hook interpreter failure is recorded as
hook_interpreter_missing and follows each caller's framework isolation policy; it is not an
unconditional exit-6 refusal of the outer command.

Reliability rules:

- A runtime process is its boot, process id, start time and owner together. Airship signals a
  process only after confirming all four, and ignores a runtime session record written before the
  process that now holds its id started.
- Time asleep does not count towards idle and stall nudges, the restart delay, the silent-turn
  limit, or move transport, handoff and self-heal limits.
- Reconnects to another host depend on why the last attempt failed. An unreachable network is
  retried after 1, 2, 4, 8 and then every 15 seconds, slowing to once a minute after 40 failures.
  An attempt that times out before the other host sends anything counts as an unreachable network. A
  host that starts to answer and then stalls is retried 3 times, then left alone for 5 minutes. A
  host that refuses this host's certificate is retried every 5 minutes. A certificate or SSH host key
  this host refuses is not retried until the host is enrolled again. `airship host check ID` ends
  the last three waits; waking from sleep ends every wait except the last.
- Caller verification only uses launch roots read at one units revision. While units keep changing,
  the service reads again every 20 ms for up to two seconds, inside the client's five-second hello
  limit, then refuses with a retryable `service_unavailable` whose `details.reason` is
  `launch_ownership_changing`.
- The service ends a local read that has not answered shortly before the client's 30 seconds are up. The
  error is a retryable `service_unavailable` with `details.stage` `response` and `details.reason` `timeout`,
  like a read the client gives up on, plus `details.command` and `details.open_requests`, the requests open
  longest as `{command, seconds}`. Reads that wait by design have no such limit. A request whose client
  leaves gives its connection back: a read is dropped, a write that has started runs to its recorded end.
- A retryable failure may carry `error.details.retry_after_s`, whole seconds. A waiting runner step
  retries no sooner than that, capped at 15 minutes. The wait counts towards the 10 minutes a runner
  waits for the service, so after a longer one it tries once more before it gives up. The limit on
  open runner turns asks for 5 seconds.
- When hosts return, the Mac app reconnects the visible conversation first, then reloads the
  conversation lists of returned hosts one at a time, 250 ms apart. If the visible conversation's
  host is still away after 2 seconds, the others go ahead.
- Each status watcher has its own bounded queue. On overflow the service drops the queue, sends
  `resync_required` and closes the subscription without slowing other watchers.
- A remote status refresh interrupts the wait for the previous reply once its request frame
  has been flushed. Concurrent refreshes share a full read. The bridge discards late replies
  by sequence number. Interrupted polls keep their channel and pool permits until the
  reply arrives or the original deadline expires. At most three long polls share each
  eight-slot channel, leaving room for full reads and commands. A refresh also interrupts
  the wait for a poll slot.
- Bridges that negotiate `status-heartbeat-v1` may answer an idle status poll with
  `{watch_cursor, unchanged:true}`. Both ends keep the last full host row. The service
  revalidates the caller and runs normal status maintenance before checking the cursor.
  A heartbeat requires the same service generation, writer revision, view and cached
  snapshot, which expires after 30 seconds. A change, cache rebuild, explicit refresh,
  error recovery or new connection requires a full reply. Older peers exchange full
  replies and keep the original `{generation, revision}` cursor. A late build cannot
  replace a snapshot whose build started later. After an early unchanged reply the
  watcher waits out the poll interval (at most five seconds) unless refreshed.

Queue messages may include `control_receipt` with `kind="clear"`, authenticated next `session_id` and next `conversation_revision`. Such a delivered row acknowledges its original accepted conversation-control operation while retaining its original `session_id` and `conversation_revision`; it has no `native_event_id`. Clients acknowledge that local control input without creating a transcript user event or applying it to another conversation's draft. Ordinary message receipts continue to identify native user events.

History rows may expose `delivery_unsettled` for their retained immutable `unit_id`. Clients offer queue/operation inspection for that unit and preserve the original delivery states. The flag is not permission to resume, edit, cancel or replay closed work; history resume reports `busy` while delivery remains unsettled.

## Notification events

`status.hosts[].events[]` is a host's event history: up to 2,000 events from the last seven days,
newest `seq` last. The engine gives every event one audience in `attention` when it is created,
from the event's `type` and the role and owner of its unit. `level` follows from it.

| `attention` | Meaning | Events | `level` |
|---|---|---|---|
| `needs_you` | Waits for a person | Decision requests; a prompt blocking an orchestrator, an agent or a lane with no orchestrator; restart limit reached for those units; an orchestrator or agent that ended without anyone asking; a refresh that cleared one of those units and could not resume it; a permission change to approve | `urgent` |
| `finished` | Work the operator started has ended | A lane or one-shot agent the operator started directly has ended | `normal` |
| `machine` | A machine needs a look | Host-level failures: a move that failed, or a framework check's own notice | `normal` |
| `activity` | Kept in history, never shown as a notification | Everything about a lane that has an orchestrator; restarts, other refreshes, routine moves; units stopped or closed on request; framework check failures; `stop_failure` (a turn ended with an error) | `quiet` |

- A prompt blocking a lane that has an orchestrator is `activity`. If the same prompt is still open
  after 10 minutes, the next health tick adds one `needs_you` event of type `blocked` whose title
  names the lane and whose body names the orchestrator. Answering it earlier adds nothing. A lane
  whose orchestrator has closed has no one to answer it, so its prompt is `needs_you` at once.
- A decision request is `needs_you` even when a lane with an orchestrator asks it.
- A permission mode change is `needs_you` once it is saved; it has no separate approval event.
- Clients show nothing for `activity`. The service never offers it to the desktop or to
  `notify.command`.
- `title` names the unit by its manual title, or by its unit name when a person or orchestrator
  chose one. Automatic titles come from conversation text and generated names such as
  `sample-1a2b3c` say nothing, so both are replaced by the role and orchestrator: "A lane of
  planner". `unit` keeps the unit name for navigation.

## Conversation display titles

Unit, history and search objects optionally include `title` and `title_source` (`manual`,
`runtime`, `generated`, `local`, or null). Titles belong to native conversations; unit names,
IDs, selectors and tmux targets remain stable. Full status frames carry changes through the
existing event stream. A new conversation starts with its own title; retained history preserves
its previous title. Clients display `title ?? name`, keep the identifier available, and never
use the title as a command target or row identity. Search matches titles and unit names as well
as transcript text.

`airship title TARGET "Improve search results"` sets a manual title (1–120 characters).
`airship title TARGET --clear` restores automatic naming. The app's Rename action edits this
display title and offers Use automatic title. The older `rename` command still explicitly
renames a unit and is separate from conversation naming.

`airship config set titles.mode local` is the default. A thread started with a prompt is named
from that prompt in its launch transaction; otherwise a local phrase appears on the first usable
confirmed or observed input. A greeting can refine when a useful topic arrives. Native titles
override local titles,
and manual titles override every automatic candidate. Local text is a heuristic, not redaction:
private topics can remain visible in the app. Notifications never carry it: see
[Notification events](#notification-events) and [Mac notifications](notifications.md).

`off` hides automatic candidates and stops automatic work, preserving manual titles.
Generated requests are disabled for every runtime because no verified hook-free invocation
is available. A saved `generated` setting behaves as local naming. No title request sends
user or assistant excerpts, credentials, or other data to a model, runtime process, account,
or provider. No raw generation seeds are retained. There is no model charge for naming.
Claude and Codex support native names and local derivation. Native names include the short
title Claude generates for its own session (`ai-title`), a Claude rename (`custom-title`) and a
Codex thread name; Airship reads them from the transcript it already follows and never requests
one. Other runtimes support local names from the launch prompt or observed input. Unsupported
or absent native metadata leaves
the last known title in place; explicit native clears restore the next candidate.

A unit name ending in `-` and 6, 8, 12 or 32 lowercase hex digits, at least one of them numeric,
is treated as a generated identifier, never an automatic title. A chosen name of that shape, such
as one ending in a date, is treated the same way; set a manual title to show it.
Claude launches with its unit name only when that name was chosen, because a named
session stops generating its own title; a generated name reported as a title is ignored.

Historical backfill uses an indexed, durable queue. Each step reads at most 64 KiB and
256 lines with a 10 ms time budget. The first record must fit in one step and identify
the retained session. Otherwise the scan ends without importing a title. Later oversized
lines are skipped through their newline in bounded steps. The queue saves the offset and
whether the scan is skipping a line. A missing transcript, a nonregular file or a runtime
without a reader ends the scan. Other I/O failures retry after one hour. Both outcomes
preserve the saved title and position. A retained offset change requeues the scan at its
saved position. A new path starts a new scan.
The service retries a failed startup configuration read or mode update every five seconds,
even with titles off or the queue empty. After success, configuration changes apply through
explicit refreshes. The worker waits for queue or mode changes or the next due time, with
at least five seconds between passes (issue 687). Unusable input does not finalize a
generic title. All candidates survive moves. Provisional title state binds transactionally and
is pruned when its launch or conversation ends.

Units advertise `title_edit_supported` when fenced title edits are available. Clients must
check this before enabling editing and pass `--launch-id`, `--conversation-revision`, and
`--expected-session` from the displayed unit. Empty expected-session means not yet bound; sent
with `--launch-id` it still matches after that launch binds its first native session.
A stale edit fails instead of targeting a replacement conversation. A title is metadata
independent of the turn: an edit is accepted while a launch, turn or session operation is in
flight, never changes the unit revision that fences them, and is announced as
`unit.title_changed`. Only a closed unit or an active move lease refuses it. Title-only search returns
one conversation hit with an empty event ID, including while transcript indexing is pending.
