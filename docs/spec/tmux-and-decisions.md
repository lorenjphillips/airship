# tmux, decisions, tick and notifications

This spec covers five things:
- the tmux substrate: the dedicated server, watched servers, `other` rows, adopt and tags;
- caller identity and the operator-only guard;
- the decisions inbox: ask, answer, verbatim relay, outside callers, anti-spoofing and caps;
- the health tick;
- notifications.

Related specs:
- [00-architecture.md](00-architecture.md): the layering;
- [cli.md](cli.md): the command catalog, envelope and exit codes;
- [config.md](config.md): config keys and permission modes (§6);
- [runtimes.md](runtimes.md): adapters, blocked-dialog detection and send timing;
- [frameworks.md](frameworks.md): refresh policy, tick checks and status extras;
- [moves.md](moves.md): the lease, parked decisions and move tags;
- [app.md](app.md): TmuxHost, the inbox UI and the notifier;
- [testing.md](testing.md).

Native libraries return errors and never print; service ownership follows [service.md](service.md). Exit codes and `error.code` strings follow cli.md §3 (the registry there is authoritative). The ones used here are:

| Exit | Meaning |
|---|---|
| 2 | usage |
| 4 | not_found |
| 5 | not_ready (retryable) |
| 6 | refused |
| 7 | unreachable |
| 8 | partial |
| 9 | ambiguous |

---

## 1. Caller identity and operator-only commands

Caller verification and per-request authorization are owned by [service.md](service.md) §§3–4
and cli.md §4. Kernel peer UID/PID, native start identity, managed/adopted ancestry and current
launch generation establish identity; pane/environment hints and forwarded JSON cannot grant
operator authority. Cleared hints and direct sockets preserve managed restrictions. Incomplete
provenance returns caller_unverified; `whoami` exposes additive verified:false and denies operator
capabilities. Parent always identifies the verified initiating unit, including forwarded starts.

Every privileged mutation revalidates process evidence; a stale connection never promotes a
unit to external. Remote service identity uses pinned per-host mTLS inside SSH stdio; raw bridge
invocation cannot assert a caller. Adopted-pane descendants remain managed. This application
boundary is not a sandbox against arbitrary same-account key/state/descriptor/process/tmux access.

Operator-only commands, explicit flags/permission confirmation phrases, lane/inbox caps and
answer-forgery protections remain exactly as cli.md §4. Every operator attempt commits a redacted
service audit record; no mutable audit file is a second authority. Framework callbacks have
restricted helper authority rather than operator authority from cleared environment.

---

## 2. tmux model

Live in-place adoptees count against host slots because their workloads consume host
resources. Watching an unadopted pane does not consume a slot; releasing an in-place
adoptee removes it from slot accounting. Adoption itself does not require a free slot,
so adopting existing workloads can put a host over its configured limit.

### 2.1 Servers

| Server | Socket | Writes | Listed as |
|---|---|---|---|
| **airship** | `-L airship` for the default home. A nondefault `AIRSHIP_HOME` selects `airship-<home-path hash>` unless config `tmux.socket` or env `AIRSHIP_TMUX_SOCKET` explicitly selects a socket. | airship only | units, plus `other` rows for untagged panes |
| **watched** | `tmux.watch`, default `["default"]`. Each entry is a socket name under `${TMUX_TMPDIR:-/tmp}/tmux-$UID/`, an absolute path, or `"*"` for every socket in that directory except airship's. `[]` turns watching off. | read-only, except adopted panes | `other` rows |

Rules enforced by `host/tmux.py`:
- **Every tmux call passes an explicit `-L` or `-S`.** "default" is resolved to `realpath(${TMUX_TMPDIR:-/tmp}/tmux-$UID/default)` and passed with `-S`. A bare `tmux` follows `$TMUX`, so without this rule a CLI running inside an airship pane would talk to the airship server.
- **`ForeignServer` exposes read verbs only:** `list-panes -a -F`, `capture-pane -p [-e] [-J]`, `display-message -p` and `show-options -pqv`. Writes need an `AdoptedPane` handle, which only `adopt` creates and which is bound to one pane id.
- **Write verbs never reach a foreign socket** for a pane that hasn't been adopted. The write verbs are `send-keys`, `set-option`, `kill-*`, `respawn-*`, `new-*`, `rename-*`, `resize-*`, `load-buffer` and `paste-buffer`. A test-only argv recorder asserts this.
- **airship never starts or configures a foreign server.** A dead or missing socket is reported as `running: false`, not as an error.
- Pane reads briefly retry a dead pane whose exit status is not yet recorded: PTY closure can precede child reaping. On the managed server only, a missing status also triggers a fresh `SIGCHLD` to recover lost child notifications in older tmux builds with libutempter ([upstream issue](https://github.com/tmux/tmux/issues/4559)). The retry budget is shared across the snapshot; signal exits and statuses still unavailable after the bounded wait retain a null exit status, never an assumed success.
- **tmux ≥ 3.2 is required**, for pane options and `display -p` formats. `doctor` fails below that version. Missing tmux is a `doctor` fail, and the app shows a "tmux not found" empty state instead of retrying in a loop.

### 2.2 Who starts the airship server

On macOS, privacy (TCC) checks made inside a pane are charged to the process that started the tmux server. airship therefore starts its server only through a registered service when one exists.

`server ensure` runs before every `new-session` on the airship socket:
1. If the server answers `list-sessions`, there is nothing to do.
2. If a server service is registered (recorded in `install.json` by `init` or `server rehost`), kickstart it, then poll `list-sessions` every 100 ms for up to 3 s.
   - macOS: `launchctl kickstart gui/$UID/<label>`.
   - Linux: `systemctl --user start airship-tmux`.
3. Otherwise, double-fork `tmux -L airship -D` with `start_new_session=True` and stdio at `/dev/null`, and record `hosted_by: "cli"`.
4. After the server starts, set these options once: `window-size latest`, `aggressive-resize on`, `set-clipboard on`, `allow-passthrough on`, `history-limit` from config `tmux.history_limit` (50000), and, so tmux stays invisible inside client chrome, `status off`, `escape-time 10`, `focus-events on` and `mouse on` (the wheel scrolls pane history instead of sending arrow keys). Also append `terminal-features xterm-256color:clipboard` if it is missing. The install record keeps `configured_pid` and `configured_rev`; a running server whose revision is older is configured again on the next `ensure`.

| Host | Service | `hosted_by` |
|---|---|---|
| macOS with the app installed | LaunchAgent `<AIRSHIP_BUNDLE_ID>.tmux` → `Airship.app/Contents/MacOS/Airship --tmux-server`, which runs `tmux -L airship -D` as a child (not exec). See app.md. | `app` |
| macOS, CLI only | LaunchAgent `party.airship.tmux` → `tmux -L airship -D` | `launchd` |
| Linux with systemd user | `~/.config/systemd/user/airship-tmux.service`, `Restart=always`. `doctor` warns when linger is off. | `systemd` |
| anything else | step 3 above | `cli`. On macOS, `doctor` warns that privacy prompts may repeat. |

`init` and `server rehost <app|launchd|systemd|cli>` write the service file but never reload a running service, because a reload would orphan the server. The service wrapper waits out a server that was started by something else. Until then, status reports `rehost_pending: true`.

Service-definition changes preserve the live tmux owner/bootstrap and are deferred if replacing
the owner could affect units. Tick periods are service scheduling configuration, not native tick
entries or a tick file lock. Native service stop/restart must preserve unit process/session identity.

### 2.3 Layout and tags

- **One tmux session per unit.**
  - The session is named exactly after the unit. Unit names match `^[A-Za-z0-9][A-Za-z0-9_-]{0,39}$` and are unique per host across roles.
  - It holds one window, named after the runtime, with `remain-on-exit on` and `automatic-rename off`.
  - Attach, stop, rename and move each address that one session.
- **Tags are pane options** (`set-option -p`) on the unit's pane. A pane the user splits off inside a unit's window has no tags, so it lists as an `other` row with `server: "airship"`.
- **State lives in SQLite** (service.md §6). Tags are a recoverable index. Repair takes exclusive ownership and reconciles verified evidence; tags never silently replace lost authoritative state or prove caller authority.

| Tag | Value |
|---|---|
| `@airship_unit` | unit name |
| `@airship_role` | `orchestrator`, `lane` or `agent` |
| `@airship_runtime` | `claude`, `codex` or `stub`. Empty for a command unit (runtimes.md). |
| `@airship_sid` | session id: known at launch for Claude, discovered for Codex |
| `@airship_started` | epoch seconds |
| `@airship_dir` | working directory at launch |
| `@airship_origin` | `launched`, `adopted` or `moved` |
| `@airship_host` | host id (also set on adopted foreign panes) |
| `@airship_parent` | the calling unit that launched this unit, if any |
| `@airship_perm` | effective permission mode: `ask`, `auto` or `unattended` (config.md) |
| `@airship_model`, `@airship_effort`, `@airship_weight` | resolved launch values |
| `@airship_framework` | framework identity `name@version+digest` (frameworks.md) |
| `@airship_move` | move id while the unit is leased (moves.md) |
| `@airship_move_failed` | id of a failed move. Cleared after 10 min. |
| `@airship_moved_from` | source host id |
| `@airship_tag_<k>` | framework tag `k` |

### 2.4 `other` rows

`status` lists every live pane on the airship server that has no `@airship_unit`, plus every pane on each watched server. Each poll captures at most `tmux.capture_budget` panes (default 40). Panes past the budget get command-based activity only, and the host gets `truncated: true`.

```json
"other": [{
  "id": "default:%7", "server": "default", "socket": "/tmp/tmux-1000/default",
  "target": "web:1.0", "session": "web", "window": 1, "pane_id": "%7", "pane_pid": 4242,
  "command": "node", "cwd": "/home/you/src/app",
  "runtime": null, "session_id": null,
  "activity": "running", "activity_reason": "node", "activity_since": 1792000000,
  "last_line": "ready on :3000", "blocked": null, "permissions": null,
  "adoptable": {"in_place": false, "reparent": false, "reason": "no claude or codex process"}
}]
```

- `id` is `<server>:<pane_id>`. A pane id is unique for the lifetime of its server.
- `runtime` is set when `claude` or `codex` is found in the pane's process tree. `session_id` and `permissions` (`source: "observed"`, from argv) are then filled in as well.
- Activity uses the same `pane_activity` code as units (runtimes.md). A Claude started by hand that is waiting on a dialog therefore shows `needs_you` and notifies (§5).
- **What `other` rows allow and refuse:**
  - `attach` works.
  - `send`, `stop`, `restart`, `rename`, `close`, `set`, `refresh` and `dialog --choose` exit 6 with `not_managed` and the hint `adopt it first: airship adopt default:%7`.
  - `peek` and `dialog` (read) work.
  - `move` on an `other` row runs an in-place adopt and then the move, as one operation (moves.md).

### 2.5 Attach

`airship attach <[host:]unit | [host:]server:pane>` is the only interactive command.
- **Plain shell:** `attach UNIT --shell` uses the recorded managed-unit cwd and host login shell (`-l`), independently of tmux and the agent. It clears tmux and managed-caller environment, requires a TTY, and rejects pane references and `--nest`. Remote shells use the same CLI over `ssh -t`.
- **Local target:** run `select-window` and `select-pane`, then exec `tmux -L|-S … attach -t <target>`.
- **Remote target:** exec `ssh -t <alias> .airship/bin/airship attach <target>`. Before
  invoking the remote CLI, probe the SSH-provided `TERM` with `infocmp`; preserve it on
  success, otherwise export `TERM=xterm-256color`. Missing `infocmp` also uses the
  fallback. This works on hosts that have never received the bundled terminfo entry.
- **Already inside tmux (`$TMUX` set):**
  - same server: `switch-client`;
  - different server: exit 6 `nested_attach` with the hint `detach first, or pass --nest`. `--nest` attaches with `TMUX` unset.
- airship sets no options on a foreign pane when attaching to it.

### 2.6 Adopt

```
airship adopt <[host:]server:pane> [--as NAME] [--role agent|orchestrator]
              [--in-place | --reparent] [--wait SECONDS] [--force] [--json]
airship release <unit>          # undo an in-place adopt; nothing is killed
```

**Session discovery** (shared by both modes; runtimes.md owns the adapter calls):
- **Claude:** find the claude pid in the pane's process tree and read `<claude config>/sessions/<pid>.json` for `sessionId`, `cwd` and `status`. If that record carries a `tmux` field, cross-check the pane id against it. If there is no record, exit 6 with `not_adoptable`.
- **Codex:** find the codex pid, then the rollout it holds open: `lsof -a -p <pids> -Fn` on macOS, `readlink /proc/<pid>/fd/*` on Linux. Select the open rollout whose first-line `session_meta` has `thread_source != "subagent"` and the pane's cwd. If none matches, or more than one does, exit 6 with `not_adoptable` and the remedy "send it a first prompt, then retry".

**Mode defaults**
- `--role agent` (the default role) defaults to `--in-place`.
- `--role orchestrator` requires `--reparent`, because it needs hooks and a brief. `--in-place --role orchestrator` exits 2 `role_requires_reparent`.

**In place.** The process keeps running where it is.
- **Needs:** a live claude or codex process and a known session id. Idle is not required.
- **Writes** pane options on that one pane only: `@airship_unit`, `@airship_origin=adopted` and `@airship_host`.
- **State records** `{server, socket, pane_id, pane_pid, origin: "adopted", in_place: true}`. Every read checks that `pane_pid` still matches. When it doesn't, the unit becomes `stopped` with the reason "adopted pane is gone" and is archived to history with its session id.
- State and the resumable spec also record the context policy and its source. Without an observed absolute limit or configured override, this is a percentage of the current best window, recalculated as observations improve (config.md §7.2).
- **The `AdoptedPane` handle allows:**
  - `send-keys` through the ready gate (§3.6);
  - bracketed paste (§3.6);
  - `capture-pane`;
  - on `stop`, killing the agent's process tree, leaves first, without touching the user's shell or pane.
- **What works:** status, activity, `last_message`, `ctx_tokens`, `send`, `wait`, `ask` (identity resolves via §1 rule 1), answer delivery by `send-keys`, history, move and `stop`.
- **What doesn't work:**
  - hook-driven refresh;
  - Codex context sizing and brief;
  - tick restarts and permission `--apply` restarts.

  Status shows these gaps as `caps: {refresh: false, restart: false}` with `caps_reason: "adopted in place: reparent to enable"`.
- **`release`** removes the pane options and native unit row. Nothing is killed.

**Reparent.** The unit restarts on the airship server under the same session.
1. **Wait for the ready gate** (§3.6). `--wait S` polls every 10 s for up to S seconds (cap 4 h). Without `--wait`, a busy pane exits 5 `busy`. `--force` skips the wait, and the in-flight turn is lost.
2. **Prepare the complete replacement launch** with the same builder used by ordinary launches: render the brief and prompts, resolve settings and permissions, build runtime resume argv and hook settings, and prepare launch files. A validation error leaves the source process, adoption state and tags intact; framework errors include a hint to fix and validate the framework before retrying. Recheck the source identity and ready gate after preparation (`--force` skips only readiness).
3. **Archive** a history record for the old pane, with `adopted_as: NAME`.
4. **Kill** the agent's process tree only, sending TERM and then KILL, leaves first.
   - If the agent was the pane's root process, the source window's `remain-on-exit` option determines whether the exited pane stays visible.
   - Otherwise the user's shell stays, and airship never types into it.
5. **Restart.** Run `start NAME --runtime R --role ROLE --resume <sid> --cwd <cwd>` on the airship server.
   - Model and effort come from the old argv. Absent flags remain null (unknown / runtime default) in status and the saved spec; reparent and subsequent restarts omit those flags even when launch defaults are configured. Explicit later setting changes still apply. Context limits follow the recorded or configured context policy.
   - Reparenting an already adopted unit keeps its recorded context policy and exact-session window observation. Resolving a default never turns it into an explicit token choice.
   - Permission flags come from **this host's** policy, never from the old argv.
6. **Return** `{unit, target, session_id, mode: "reparent", from: {server, pane_id}}` (cli.md §6.6).

**Migrating from another supervisor.** Stop or disable the other supervisor's restart for this session first, leaving the current agent running. Wait for the session to be idle with no dialog or draft, then run `airship adopt <server:pane> --reparent`. Verify there is exactly one live copy of the conversation across the source and managed panes before continuing work. A source pane's exit message does not prove that its supervisor has stopped restarting it.

Reparent returns envelope warnings `adoption_remain_on_exit` when the source window has `remain-on-exit on`, and `adoption_wrapper` when the source or an enclosing shell command contains an exit-line printer or loop. These are warning signs of a possible restart mechanism, not proof of another supervisor. Airship does not disable it or change the source window's options; the warning hint gives the migration procedure above. Neither warning prompts or changes the successful exit code.

The saved adoption spec uses `settings.preserve_runtime_defaults` to retain which model/effort flags were absent. Resolution still accepts explicit later overrides and saved non-null unit values before considering this absence; configured launch defaults cannot fill it.

Reparenting is the only way to give an in-place unit full capabilities. The app runs `adopt … --wait 14400 --json` detached, with its log at `$AIRSHIP_HOME/jobs/adopt-<ts>.log` (app.md).

### 2.7 Status additions

Host:
```json
"tmux": {"version": "3.4",
         "server": {"socket": "/tmp/tmux-1000/airship", "running": true, "pid": 812,
                    "hosted_by": "app|launchd|systemd|cli", "service": "party.airship.tmux", "rehost_pending": false},
         "watched": [{"name": "default", "socket": "/tmp/tmux-1000/default", "running": true, "panes": 6}],
         "truncated": false}
```

Every unit gains:
- `server`: `"airship"`, or the name of a watched server for in-place units;
- `socket`;
- `target`: always a valid argument to `attach`.

---

## 3. Decisions inbox

### 3.1 Record

Each decision is one authoritative SQLite row on its host; service transactions commit state/revision/event together. Legacy decision JSON files are importer inputs.

```json
{"id": "d-7f3a2c91be04", "host": "box-a",
 "asker": {"kind": "unit", "unit": "planner"},            // or {"kind":"external","label":"nightly-ci","caller_host":"studio","via_unit":null}
 "created": 1792000000, "status": "open",                 // open | answered | moving
 "question": "Ship the retry change behind a flag?", "recommendation": "Yes, flag defaults off",
 "options": ["Yes, flag defaults off", "No, ship on"], "context": "Diff touches the queue worker.",
 "answer": null, "answered": null, "answered_by": null,   // answered_by: {kind:"operator", client:"app|cli", host, tty?, ssh_client?}
 "delivery": "pane",                                      // pane | poll
 "delivered": false, "delivered_at": null, "delivered_via": null,   // send | hook_stop | hook_session_start | tick | poll
 "moving_from_status": null, "moving_to": null}
```

The full field list (including `asker_live`, `age_s` and the `core` asker kind) is the `decision` shape in cli.md §9.1.

- The id is `d-<12 hex>` (random), unique across hosts. Ids are not host-qualified, so commands that take an id also accept `--host`.
- The `asker` is fixed at creation. `rename` rewrites `asker.unit` in one revision-checked transaction.

### 3.2 Who may ask

`airship ask --question Q --rec R [--option O]… [--context C] [--as LABEL] [--json]`

| Caller (§1) | Result |
|---|---|
| Unit whose role is `lane` | exit 6 `lane_cannot_ask`, **even with `--as`**. Hint: end with `BLOCKED: <question> — recommend: <answer>`. |
| Unit with `caps.inbox` (orchestrators, or agents started with `--cap +inbox`) | asker `{kind: "unit"}`. `--as` is ignored with warning `as_ignored`. The answer is typed into its pane. |
| Unit without `caps.inbox` (a plain agent) | allowed only with `--as`. Asker `{kind: "external", label, via_unit}`. The answer comes back by polling only. |
| External | `--as LABEL` is required, else exit 2 `as_required`. The answer comes back by polling only. |

- Labels match `^[a-z0-9][a-z0-9._-]{0,31}$`.
- An external answer is **never** typed into any pane.
- On success the command returns `{decision, delivery: "pane"|"poll", hint}` (cli.md §6.8) and, in text mode, prints:
  - for a unit asker: `queued <id>; the answer arrives as a message starting with [answer <id>]`;
  - for an external asker: `poll with airship decisions get <id> --wait 3600`.

### 3.3 Caps

Every cap is checked before anything is written. A failed check changes nothing.

| Limit | Value | Exit, code |
|---|---|---|
| `question` length | 200 characters (fixed) | 2 `field_too_long` (names the field and the cap) |
| `--rec` length (required, non-empty) | 600 (fixed) | 2 `field_too_long`; empty → 2 `bad_args` |
| `--context` length | 400 (fixed) | 2 `field_too_long` |
| options | at most 6, each ≤ 200 (fixed) | 2 `field_too_long` |
| open decisions per asker key (`unit:<name>` or `label:<label>`) | config `decisions.max_open` (5) | 6 `ask_cap`. Hint: batch related items into one decision, or make the call. |
| open external decisions per host, across all labels | config `decisions.max_open_external` (20) | 6 `ask_cap_host` |
| any field matching the forgery pattern (§3.7) | always | 6 `answer_forgery` |

### 3.4 Answer

```
airship answer <id> (--text T | --accept | --choose N) [--host H] [--operator] [--json]
airship answer --accept-all [--ids ID,…] [--asker A] [--host H|all] [--operator] [--json]
```

- **Text:** `--text` is stored verbatim. The only change is stripping trailing whitespace; inner newlines are kept.
- **Accept:** `--accept` stores the recommendation text exactly.
- **Choose:** `--choose N` stores `options[N-1]` exactly.
- **Accept all:** `--accept-all` accepts every open decision on the target hosts (or only `--ids`, or only one `--asker`). Each one is reported as `answered` or `skipped`, with a reason.
- **Errors:**
  - an answered decision exits 6 with `already_answered`, and its delivery state is shown. Follow up with `send`.
  - a `moving` decision exits 5 with `decision_moving`. The app queues the answer and retries it after the move (moves.md).
- **Routing.** Without `--host`, the decision is looked up locally first, then across hosts. An id found on more than one host exits 9. A remote answer carries authenticated origin-service delegation (§1).
- **Delivery.** After the record is written, delivery is attempted once right away (§3.5). The result reports `delivery: "sent"|"queued"|"poll"` with `reason` when queued (cli.md §6.8).

### 3.5 Verbatim relay

**The message** is `[answer <id>] Q: <question> — A: <answer>`.
- When several answers are pending for one unit, they are joined in `answered` order by a single newline and delivered together.
- Nothing is summarized, re-cased or reformatted. Stored text equals delivered text, byte for byte, apart from the transport rules below.

**Channels** (inbox units only). A channel is used only when the ones before it can't deliver.

| # | Channel | When | Runtime |
|---|---|---|---|
| 1 | **Send now** | at answer time, if the ready gate passes | any |
| 2 | **Stop hook** | the unit is mid-turn. Its next Stop returns `{"decision":"block","reason":"Answers arrived while you were working:\n<messages>"}`. This channel beats the refresh request. | hooks (Claude) |
| 3 | **SessionStart** | the unit was down, or is resuming. The answers are injected under "Answers received while you were away". | hooks (Claude) |
| 4 | **Tick** | every fast tick (60 s) and every full tick, through the ready gate | any. For Codex this is the main path. |

**Internal claims and uncertain external delivery.** Service transactions serialize decision and unit claims; idempotent acceptance is not exactly-once native input. See service.md §7.
1. It selects answered, undelivered decisions under the durable unit input claim and revision checks. Native sends persist `delivery_unknown` and `delivered:false` with attempt channel/time **before** emitting.
2. Confirmed submission becomes `answered`, `delivered:true`. Any error after attempted input, or process death, leaves uncertainty fenced from every later input channel. Only a failure before input may restore pending delivery. No Return or answer is retried after uncertainty. Before input, a host-local attempt receipt records the exact native text (including a whole batch), timestamp, input token, runtime, pane/socket/process, launch/start and session identity, plus a transcript offset when available.
3. Hooks commit attempt intent before writing native stdout. CLI death, partial write or disconnect leaves DeliveryUnknown; neither hook nor terminal may replay it. Stdout completion alone does not confirm native receipt. This intentionally tightens the legacy loss window. Hooks cannot claim uncertain records.
4. The answer command observes late confirmation within a total 10-second grace from attempted input, including the adapter's own wait. While grace is open, public `delivery_pending:true` suppresses the Check Terminal hint and clients show “Confirming answer…” with answers disabled. If still unconfirmed at return, `answer` succeeds with `delivery:"unconfirmed"`; this acknowledges the saved operator answer without falsely reporting failure or confirmed delivery. Unknown answers remain visible in default `decisions ls` and status with the Check Terminal hint after grace. Re-answer and waited get exit 5 `decision_delivery_unknown`. Operator-only `decisions resolve <id> --operator` closes the record as `resolved` without typing or asserting delivery. Accept-all excludes unknown records.
5. Both ticks, status, decision reads and submit hooks reconcile uncertainty without input. The original unit and session identity must still match. A submit hook with exact native text, a native transcript user event with exact whole text and a timestamp at or after the attempt (allowing one second for native timestamp precision), or the adapter's existing submit signal confirms delivery. The generic adapter signal is eligible only until another native input attempt supersedes the saved token; an unrelated hook prompt cannot confirm an old answer. Exact transcript evidence remains eligible after later input. Partial, stale, assistant, different-text and different-session events do not confirm. Resolved records stay closed. Confirmation clears the hint/error and removes the decision from status attention items, so app cards clear on the next frame. Legacy unknown records without a saved attempt remain fenced for explicit resolution.

**Transport rules** (`Runtime.send` and `Runtime.submitted`, runtimes.md §10, which owns them):
- **All typed text**, single- or multi-line: `load-buffer` from stdin and `paste-buffer -p -d` (bracketed paste, so newlines don't submit), wait 0.4 s (Claude) or 0.6 s (Codex), then `Enter`.
- **Post-check, within 5 s:** the runtime confirms the submit (Claude: UserPromptSubmit after t0; Codex: the input box is empty and a turn started).
  - If it isn't confirmed, log `not_submitted`; never send another `Enter`, which might act on a new dialog.
    airship never clears what is in the box.
- Decision answers additionally observe the bounded grace above, and later reconcile runtime evidence. Observation never repeats a paste or Enter.
- **Hook channels** carry the text as JSON strings, unchanged.

**Outside callers.** The answer reaches an external asker only through polling:
- `decisions get <id> --wait S` blocks, checking every 2 s, until the status is `answered` (exit 0) or S runs out (exit 5 `not_answered`, with the still-open decision in `data`).
- The first `get` that returns an answer sets `delivered_via: "poll"`.

**Asker lifecycle**
- **Stopped, exited or in history:** answers stay pending. Channel 3 or 4 delivers them when a unit with that name runs again, including after `history resume`.
- **Live after a forget:** `decisions ls` marks a decision `asker_live: false` when no unit or history record of that name exists. It can still be answered, and the answer is kept.
- **Moves:** an orchestrator's open and undelivered decisions travel with it as `moving` (moves.md §12.4).

### 3.6 Ready gate, send and outbox

`delivery.ready(unit) -> ""` means ready. Otherwise it returns the first reason that applies, in this order (the same order as runtimes.md §7; the `error.code` is in brackets):

| Reason | Condition |
|---|---|
| `not running` (`not_running`) | dead pane, or exit line |
| `moving` (`unit_moving`) | `@airship_move` is set |
| `refreshing` (`refreshing`) | refresh `phase` is non-empty (runtimes.md §9) |
| `dialog open` (`dialog_open`) | the adapter's `blocked()` returns a dialog (runtimes.md §6.3) |
| `busy` (`busy`) | the adapter says a turn is active. Claude: hook state is not `idle` or `waiting` with `notify_type` `idle_prompt`. Codex: the rollout turn is open, or the busy indicator is on screen. |
| `draft in input` (`draft_in_input`) | undimmed text sits in the input box. Dim text is the runtime's suggestion and counts as empty. |

`airship send <[host:]unit> (--text T | --file F | --stdin) [--queue] [--json]` is agent_safe and works for any caller:
- it runs the forgery check (§3.7) first;
- if the gate passes it sends, with the §3.5 transport and post-check, and returns `result: "sent"`;
- if the gate fails and `--queue` is set, it appends to `state.outbox[]` (at most 20 entries, else exit 6 `outbox_full`) and returns `result: "queued"` with the gate's `reason`;
- if the gate fails without `--queue`, it exits 5 with the reason's code.

The tick flushes the outbox in order through the gate, after answers. A new `send`
yields before taking the input claim when answers or an outbox head are pending;
with `--queue` it appends without holding that claim. This keeps sustained producers
from starving the answer channels. Answers can pass an uncertain outbox head without
retrying that head. The gate rechecks pending answers immediately before ordinary
input, including when an answer arrived after the input claim was taken.
`send` never types into a pane that has a draft, and never presses Esc.

### 3.7 Anti-spoofing

Only core's own relay may produce answer messages.

- **The pattern** is `(?i)\[\s*answer\b`, matched anywhere after whitespace is collapsed (cli.md §4.2). This is `policy.forbid_forgery(text)`, and a match raises exit 6 `answer_forgery`.
- **Checked on:**
  - `send` text and files, and outbox entries;
  - `start --prompt` and `--prompt-file`;
  - `restart --message`;
  - `move --note`;
  - every `ask` field;
  - framework tick-check actions.
- **Exempt:** answer text is not checked, because the operator wrote it.
- **The relay path** (`delivery.deliver_answers`) is the only caller allowed to skip the check. It takes a `Decision` list, never free text.
- **No answers from agents.** Agents can never answer (§1, exit 6 `operator_only`). The briefs say so (frameworks.md).

### 3.8 Read commands and status

```
airship decisions ls [--host H|all] [--status open|answered|delivery_unknown|resolved|all] [--asker NAME] [--json]   # agent_safe
airship decisions get <id> [--host H] [--wait S] [--json]                                  # agent_safe
```

- `ls` defaults to `--status open`, which includes `moving` and `delivery_unknown` decisions.
- `status` carries the open, moving and uncertain decisions per host as `decisions[]`, with `asker_live` and `age_s`.
- Files older than `decisions.keep_days` (90) are pruned by the full tick, but only once they are answered and delivered, or explicitly resolved. Unknown deliveries are retained until resolution.

---

## 4. Health tick

### 4.1 Schedule

The service schedules fast reconciliation at tick.fast_seconds (default 60 s) and full
passes at tick.every_minutes (default 10). Native tick/scheduler entries are not installed.
Explicit `tick`/`tick --fast` ask the service for a bounded pass, preserving output and skipped
semantics. Non-overlap is enforced by service admission/DB claims rather than a file flock.
Service startup/shutdown and offline migration are defined in service.md §§5, 8.

### 4.2 Per-unit order

For each unit on this host, the tick goes through the steps in order and stops at the first one that acts:

| # | Step | Tick | Rule |
|---|---|---|---|
| 1 | skip | both | Leased (`@airship_move`): `moving (<id>)`. Refresh phase set: `refreshing`. |
| 2 | **restart** | full | The pane is dead or shows the exit line, and `caps.restart` and `auto` are on. The first sighting records `exited_seen`. After `tick.restart_after_minutes` (30) still down, the unit restarts with `--resume <sid>` and the message "Restarted by the airship tick after it exited." At most `tick.max_restarts` (3) per 6 h; after that the unit gets `restart_giveup`, an urgent notification, and no more restarts until `airship restart`. Never restarts in-place adoptees or a leased orchestrator after a reboot. |
| 3 | **answers** | both | Pending answers through the gate (§3.5, channel 4). |
| 4 | **outbox** | both | Flush in order (§3.6). |
| 5 | **pending apply** | fast | Explicit `--apply idle` restarts once the gate passes and the same conversation can be resumed; otherwise reports `restart needed` without stopping the unit (config.md). Deploy pushes wait for the next restart. |
| 6 | **blocked** | both | Re-run `blocked()` on units that have no hooks, and fire notifications (§5). |
| 7 | **framework checks** | full | Covered in §4.3. |

After the skip checks, both tick modes reconcile `derived:*` context limits against the
best known session window, even with `auto off`. This updates state and the saved spec
without input or lifecycle actions. Explicit limits remain unchanged. A lower derived
limit below current usage waits for the next ordinary Stop-hook refresh check; tick
does not initiate refresh. Dry runs do not persist reconciliation.

**Host-level steps** (full tick unless noted):
- **Sweep:** dead oneshot and agent panes past a 60 s grace go to history. Frozen move sources are never swept.
- **Move GC:** the moves.md §15.2 duties (auto-resume, self-heal, reservation TTL, retention).
- **Status extras:** `status.collect` refresh when its TTL has expired (frameworks.md).
- **Watched servers:** `blocked()` on `other` rows that have a runtime. This runs on both ticks.
- **Pruning:** decisions (§3.8) and notification projections (§5.4).

`airship auto <unit> off` disables steps 2 and 7 but keeps steps 3–6.

### 4.3 Framework tick checks

- The tick runs each enabled check whose `every_minutes` has elapsed. Each check gets one `tick.check` request covering its `applies_to` units that pass the ready gate.
- **Limits on what a check may send:**
  - at most one message per unit per tick;
  - at least `ticks.min_gap_minutes` between framework messages to a unit, tracked in state as `framework_sent_at`.
- **Actions** are `{unit, kind, text}`:
  - Hooks return plain text. Core adds `[airship-tick HH:MM <check-id>]` using the host's local time, replacing any leading tick stamps from older hooks. `kind: "send"` is delivered as `[airship-tick HH:MM <check-id>] <text>` through the gate and the forgery check. If the gate fails, the action is dropped; it is never queued.
  - `kind: "notify"` becomes a `framework` event (§5) with the check id as the dedupe key.
- **A failing check** (crash, timeout, `ok: false`, or a forgery hit) is skipped for this tick. It is added to `status.framework.errors[]` and produces one notification per check per 24 h. Core steps are unaffected.

### 4.4 Output

```json
{"host": "box-a", "fast": false, "actions": [
  {"unit": "planner", "step": "answers", "result": "sent", "ids": ["d-7f3a2c91be04"]},
  {"unit": "fix-login", "step": "restart", "result": "waiting", "detail": "exited 12 min ago; restart at 30"},
  {"unit": "planner", "step": "framework", "check": "idle", "result": "skipped", "detail": "busy"}]}
```

`--dry-run` computes these actions and changes nothing.

---

## 5. Notifications

### 5.1 Events

The service commits a notification event with its state transition in SQLite:

```json
{"seq": 1042, "ts": 1792000123, "host": "box-a", "type": "blocked", "level": "urgent",
 "unit": "planner", "title": "planner needs you", "body": "Bash(rm -rf dist) — Do you want to proceed?",
 "key": "blocked:planner:9f2c…", "data": {"kind": "permission", "options": ["Yes", "No"], "fingerprint": "9f2c…"}}
```

- Public notification seq remains monotonic per host; private DB generation/cursor is separate. Allocate the event sequence in the state/event transaction; publish only after commit.
- **Dedupe:** an event is written only if its `key` isn't already in the notification-dedupe table, checked in the same state/event transaction. That means whichever path sees a condition first (the hook, the fast tick, `status` or `wait`) is the one that fires it.
- A key is cleared when its condition clears. For example, a `blocked` key clears when the dialog's fingerprint disappears, so the same dialog showing up again later notifies again.

| type | level | Key | Emitted by |
|---|---|---|---|
| `decision` | normal | `decision:<id>` | `ask` |
| `blocked` | urgent | `blocked:<unit>:<fingerprint>` | the Claude Notification hook (state `waiting`, `notify_type` not `idle_prompt`/`auth_success`), the fast tick, `status`, `wait`. Covers units and agent `other` rows. Kinds: `permission`, `question`, `trust`, `login`, `bypass_confirm` (runtimes.md). |
| `exited` | normal | `exited:<unit>:<started>` | the tick, on first sighting of an exit |
| `restarted` | quiet | `restarted:<unit>:<ts>` | the tick |
| `restart_giveup` | urgent | `giveup:<unit>` | the tick |
| `refreshed` / `refresh_giveup` | quiet / normal | `refresh:<unit>:<ts>` | refresh (frameworks.md) |
| `stop_failure` | normal | `stopfail:<unit>:<ts>` | Claude StopFailure hook |
| `move` | `frozen` urgent; `rolled_back` and `release_pending` normal; `moved` quiet | `move:<id>:<state>` | moves.md |
| `framework` | normal | `fw:<check>:<unit>:<key>` | tick check `notify` actions |
| `framework_error` | normal | `fwerr:<check>:<day>` | the tick |
| `permission_changed` | normal | `perm:<host>:<changed_at>` | config.md (CLI, file edit, another machine) |

**App-only events** come from polling state and are not written by hosts:
- host unreachable for more than 30 s;
- low memory below 15 %.

### 5.2 Channels

| Channel | How | When |
|---|---|---|
| **App** | reads `events[]` from each host's status (the events after the last `seq` it saw per host) and posts a UNNotification. If notifications are denied it falls back to `osascript` (app.md). | always, while it runs |
| **Desktop** | macOS, after a GUI session check (`launchctl managername` = `Aqua`): when the Airship app is installed (`~/Applications` or `/Applications`), start it hidden (`open -g -j -b party.airship.app`) so it posts the event under its own name; otherwise `osascript display notification`. Linux: `notify-send` when a display is available | `notify.desktop: "auto"` (default): only when no app has read this host's status in the last 60 s. `true` always fires; `false` never does. |
| **Command** | `notify.command` argv, spawned detached with the event JSON on stdin and a 10 s timeout. Failures go to `logs/airship.log`. | each event at or above `notify.command_level` (default `normal`). Pushed to every host through `host.json`, for phone push from headless hosts. |

- **App seen.** Every app spawn sets `AIRSHIP_CLIENT=app`, which the CLI forwards to remote hosts. When a `status` call (including `status --watch` frames) comes from an `app` client, each host it reads records the app-seen table with the timestamp, and that is how `"auto"` suppresses duplicate desktop popups.
- **Quiet** events never use the desktop or command channels; the app shows them without sound.

### 5.3 Answering a dialog without a terminal

```
airship dialog <[host:]unit|server:pane>                                  # agent_safe: returns blocked{} or null
airship dialog <target> --choose N --fingerprint F --operator             # operator-only (§1)
```

1. `--choose` re-captures before every key; only the fingerprinted live menu receives input.
2. The adapter navigates from its current highlight, then sends one Enter. No printable digits.
3. Closure after submission is confirmed within 3 s and recorded in unit state. The same choice
   retried after closure returns success without keys. Closure by someone else is `dialog_closed`;
   mismatch is `dialog_changed`; unsupported menu is `dialog_unanswerable`; uncertain submission
   is `dialog_unconfirmed` (all exit 5, each with a recovery hint). Never resend an uncertain Enter.
4. On a foreign pane it requires an in-place adopt first; otherwise it exits 6 `not_managed`.
5. The action is committed as a service audit record. Clearing notification dedupe does not clear app cards:
   clients reconcile cards with current `blocked`, and clear a successful answer immediately.

### 5.4 Retention

The service notification read projection retains the last 2,000 entries or 7 days, whichever is fewer. Notification-dedupe rows expire when their condition clears or after 7 days. The internal durable control event log has independent retention/cursor rules in service.md §6; projection retention must not silently drop committed control events for subscribers.

---

## 6. Config keys

All keys are optional. config.md owns the schema.

```json
"tmux":      {"socket": "airship", "watch": ["default"], "history_limit": 50000, "capture_budget": 40},
"decisions": {"max_open": 5, "max_open_external": 20, "keep_days": 90},
"tick":      {"every_minutes": 10, "fast_seconds": 60, "restart_after_minutes": 30, "max_restarts": 3},
"notify":    {"desktop": "auto", "command": null, "command_level": "normal"}
```

Field-length limits for `ask` are fixed, not config (cli.md §4.2).

## 7. Implementation ownership

Engine host/tmux owns socket-specific server operations; identity owns caller evidence; decisions,
delivery, observations and notifications own their state machines. Storage owns their SQL and
transactional events; executable service owns scheduling. No domain module writes shared JSON
or runs a native manager during tests. The crate/module graph is service.md §1. Mutable record
paths mentioned in legacy fixtures are importer inputs, never native parallel authorities.

---

## 8. Tests (part of the e2e gate; stdin closed; assertions on JSON and exit codes)

**tmux**
- Per-test `-L` sockets, plus a fake default server at `-S $TMUX_TMPDIR/tmux-$UID/default`.
- A stub Claude started by hand on the fake default server shows as an `other` row with `runtime: "claude"`. `send` to it exits 6.
- After an in-place adopt, `send` lands. After `release`, the pane is an `other` row again.
- `adopt --reparent` keeps the session id and runs on the airship server.
- The argv recorder sees zero write verbs on a foreign socket before adopt.
- The CLI run inside an airship pane still reads the real default server.
- A dead default server reports `running: false` and nothing is started.
- `server ensure` with no service records `hosted_by: "cli"`.

**Decisions**
- A lane asking exits 6, with and without `--as`.
- An agent with no inbox and no `--as` exits 2 `as_required`. With `--as` it gets `delivery: "poll"`.
- The per-asker cap and the per-host external cap each exit 6, and no file is written.
- A field matching the forgery pattern (e.g. `[answer d-…`, `[ ANSWER x`) exits 6 on `ask`, `send`, `start --prompt`, `restart --message`, `move --note`, and is dropped from a tick action.
- `answer` from a managed pane exits 6 `operator_only`, including through `env -u TMUX -u AIRSHIP_UNIT` (the ancestry rule). An external caller without `--operator` exits 2.
- **Byte-exact delivery** in the stub's received log over all four channels, including a multi-line answer through bracketed paste.
- **Concurrency:** the Stop hook, the fast tick and `answer` race on one unit, and every answer is delivered exactly once.
- A delayed submit confirmation reconciles within the answer wait or later through hooks, both ticks and status. A missing receipt stays `delivery_unknown`; tick, hooks and re-answer never replay it. Explicit resolution sends no input. Replaced units and unrelated input cannot confirm old attempts.
- An external `ask --as nightly` then `decisions get --wait` round-trips, and no pane receives the text.
- Answering a `moving` decision exits 5.

**Tick**
- An exited orchestrator restarts after the grace period with the same session id. After `max_restarts`, `restart_giveup` fires once.
- `auto off` keeps answer delivery.
- A framework check that crashes leaves answers and restarts working and fires one `framework_error`.
- A framework message inside `min_gap` is not sent.

**Notifications**
- A stub `@dialog permission` produces `needs_you` and exactly one `notify.command` call per fingerprint across the hook, fast tick and status paths. The same dialog reappearing after it clears notifies again.
- `dialog --choose` with a stale fingerprint exits 5.
- With `app_seen` fresh, `desktop: "auto"` fires no desktop popup.

## Native terminal supervisor

`terminal.backend` selects `tmux` (default) or `supervisor` for future managed launches.
`terminal.units.<unit>` overrides the backend for a named unit. A host may override these
keys under `hosts.<host>.terminal`; a host unit override wins over a global unit override,
then the host backend wins over the global backend. Editing configuration never rehosts a
live unit. Restarts retain their recorded backend. Adopted panes remain on tmux.

The single native executable's private `_terminal-supervisor` mode owns one PTY independently
of the host service. Launch intent and the supervisor process identity precede runtime spawn;
the existing release gate records the verified PTY child identity before runtime execution.
Private owner-only receipts and sockets live in the engine run directory. Version 1 requests
require the receipt capability and a matching kernel peer UID. Receipts pin boot, PID and
native process start identity; stale PIDs never authorize terminal input or tree termination.
The same-account trust boundary remains the one described in service.md.

The supervisor drains output without viewers. It retains one MiB of byte replay and 2000
parsed scrollback lines. Reattachment supplies a parsed terminal snapshot and an output offset;
readers outside the replay window receive a fresh snapshot. A reader cannot hold the parser
lock while writing to a client. At most eight bounded client requests run concurrently.
Interactive viewers receive changed parsed screen snapshots so runtime alternate-screen switches
do not overwrite the viewer's saved shell screen. Terminal dimensions are bounded to 200 rows by 500 columns. Peek uses parsed screen and history,
including alternate-screen state. Attach forwards raw input, propagates size changes, restores
terminal modes on normal/error exit and detaches on Ctrl-]. EOF/disconnection detaches the
viewer without terminating the runtime. Send retains the service ready gate and honors native
bracketed paste; interrupt sends the configured key through the PTY. Explicit stop uses the
existing verified process-tree termination and retains the final terminal until close/restart.

Native supervision remains opt-in while the full cross-platform terminal gate is pending.
Runner steps use additional supervised PTYs with distinct execution identities and the parent
unit's launch ownership. Each step records its supervisor identity before spawn and its PTY child
identity before release, and retains the same stop, output and completion gates as tmux windows.
Step PTYs do not create additional unit sessions or replace the runner's primary terminal.
Live rename updates authenticated supervisor registrations for the primary terminal and its steps.
Pane identities and launch-keyed sockets remain stable, preserving attached viewers, native session
identity and running processes. Legacy receipts without separate pane registration retain their
original pane identity. The ordinary persisted rename intent fences uncertainty; an incomplete
external rename is never replayed automatically.
The terminal parser uses the vt100-compatible vt100-ctt 0.17.1 library with optional UI features
disabled. It preserves dim placeholder attributes required by the ready gate while remaining
compatible with the native process-inspection dependency's memchr constraint. No existing tmux
session is relaunched.
