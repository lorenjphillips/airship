# 00 — Architecture

Read this first. It fixes the vocabulary, the process model, the on-disk layout, the package
layout with each module's public interface, the build order and the contributor rules. The
other spec docs go deeper on one area each and must agree with this one:

| Doc | Covers |
|---|---|
| `cli.md` | command tree, flags, envelope, exit codes and the `error.code` registry, caller identity rules, `guide`, `commands --json`, output shapes |
| `config.md` | `config.json`, `host.json`, permission modes (ask / auto / Full Access), model/context resolution keys, env overrides, files outside the home, `uninstall` |
| `runtimes.md` | the `Runtime` adapter contract; Claude Code, Codex and stub adapters; hooks, ready gate, delivery, refresh cycle |
| `frameworks.md` | framework contract (API 1), merge rules, hooks, runners, default and `none` |
| `moves.md` | `move`, `evacuate`, preflight report, records, transport, rollback |
| `tmux-and-decisions.md` | tmux servers, `other` rows, adopt, caller resolution, inbox, answer relay, tick, notifications |
| `app.md` | the macOS app (thin client over the CLI) |
| `testing.md` | fakes, e2e harness, crash matrix, scrub, CI legs |
| `porting-map.md` | where every predecessor function lands |

This doc and `cli.md` are the authorities. Where a deeper doc disagrees with them on a
cross-cutting rule (names, flags, exit codes, `error.code` strings, JSON field names, layout,
layering, state layout, process model), they win and the other doc is fixed. Inside its own
area (a module's internals, an algorithm), the deeper doc is the detail.

---

## 1. What airship is

A self-hosted control plane for Claude Code and Codex agents running headless in tmux on
machines you own, connected over plain ssh. No daemon, no relay, no account.

- **One CLI** (`airship`), stdlib Python 3.12+, shipped as one zipapp. Every command supports
  `--json`, has a stable exit code, and never prompts. `attach` is the only interactive command.
- **Units**: managed sessions (orchestrators, lanes, agents) placed by capacity across hosts.
- **Decisions inbox**: units ask; only the operator answers; answers are delivered verbatim.
- **Automatic context refresh** (handoff → clear → re-inject → resume) for Claude; sized
  auto-compact for Codex.
- **Health tick**: restarts, answer delivery, dialog detection, framework nudges.
- **Moves**: carry a running unit (workspace, session, decisions) to another host and resume it
  there, with preflight, rollback and resume. First-class, zero-config on any git repo.
- **Frameworks**: the working method (roles, brief, tiers, refresh words, tick checks, status
  extras, move hooks) is data plus executables in a directory. `default` ships; `none` is core
  only; any block is replaceable.
- **Clients**: the macOS app, the Claude plugin/skill, scripts and other agents all call the
  same CLI. Nothing talks to tmux, ssh or the runtimes except the CLI (one exception: the app's
  `--tmux-server` launchd helper, §4.5). The optional mobile HTTP adapter (§3.7) also calls the CLI.

Names (fixed): brand **airship**; command `airship`; Python import package `airship`;
distribution/PyPI/Homebrew name `agentairship`; home `~/.airship` (`AIRSHIP_HOME`); env prefix
`AIRSHIP_`; tmux socket `-L airship`; tmux user options `@airship_*`; JSON schema id
`airship/v1`.

---

## 2. Components

```
                 ┌──────────── controller (any host holding config.json) ────────────┐
  operator ──▶   │  airship CLI ──┬─ local: in-process dispatch                       │
  app / skill ─▶ │                └─ remote: ssh <alias> .airship/bin/airship … --json│
  other agents ▶ └───────────────────────────────┬───────────────────────────────────┘
                                                 │ ssh (BatchMode, shared ControlMaster)
         ┌───────────────────────────────────────┴──────────────────────┐
         ▼                                                              ▼
   host "studio"                                                  host "box-a"
   ~/.airship/bin/airship (wrapper → lib/airship.pyz)             (same layout)
   tmux -L airship  ── one session per unit ── claude | codex | runner
   tmux default     ── user's own panes (read-only `other` rows; adoptable)
   scheduler ── airship tick --fast (60 s) · airship tick (10 min)
   runtime hooks ── airship hook claude <event>
   detached helpers ── clear watcher · move driver · move host jobs · adopt --wait
```

| Component | Lives in | Role |
|---|---|---|
| CLI | `airship/cli/` | argv → `Ctx` → handler (local, forwarded or fan-out) → envelope + exit code |
| Catalog | `airship/cli/catalog.py` | single command table: argparse, help, `commands --json`, guide, `docs/cli.md`, agent_safe flags |
| Host substrate | `airship/host/` | tmux servers, process table, OS metrics, scheduler, tmux-server hosting |
| Runtime adapters | `airship/runtimes/` | everything runtime-specific: argv, hooks, session ids, screens, rosters, session carry |
| Repo layer | `airship/repo/` | git helpers, repo identity, host repo index, checkout/mirror resolution, owned worktrees |
| Core services | `airship/core/` | units, state, activity, status, placement, policy, permissions, models, decisions, delivery, hooks, refresh, tick, notify, adopt |
| Framework loader | `airship/framework/` | load/merge/validate frameworks, render templates, call framework executables, compile roles |
| Moves | `airship/moves/` | move/evacuate protocol, preflight checks, workspace snapshot/land, deps, freeze |
| Install | `airship/install/` | `init`, `doctor`, `uninstall`, `host add/deploy`, `skill install`, `tour` |
| Built-in data | `airship/data/` | JSON Schemas, guide/mechanics templates, built-in frameworks `default` and `none` |
| App | `app/` | SwiftUI + Ghostty thin client; reads `status --watch` JSONL, runs CLI commands |
| Integrations | `integrations/claude-plugin/` | plugin with `bin/airship` shim and generated skill |

---

## 3. Process model (no daemon)

Work happens only in these execution contexts. None is long-lived except the tmux server,
the panes it hosts and the explicitly started foreground mobile bridge (§3.7).

### 3.1 CLI invocation
- `airship <cmd> …` parses via the catalog, builds `Ctx`, resolves the target host
  (`--host ID|auto|all` or a `host:name` target) and runs the handler.
- **Local target**: handler runs in process.
- **Remote target**: `transport.call` runs `ssh <alias> .airship/bin/airship <argv> --json` with
  `AIRSHIP_FORWARDED=1` and returns the remote envelope. Forwarded calls cannot forward again,
  except for an exact `doctor` request without flags or stdin: this terminal read-only hop
  lets mesh workers check their peers without recursion, repair or fan-out. Blocked `call`
  requests return usage `bad_args`, never a transport-unreachable error.
- **`--host all`**: parallel fan-out (threads); transport failures become unreachable entries.
  Answered check reports retain their checks and worst verdict, even on a nonzero exit.
  Exit 8 applies when a host's command could not complete; failed check verdicts retain the
  command's own exit (doctor 6, framework validation 14).
- Streaming commands (`move`, `evacuate`, `status --watch`) emit JSONL event envelopes, then a
  final envelope.

### 3.2 Runtime hooks
- Claude units launch with a per-session `--settings` file (written to the unit dir) that
  registers `airship hook claude <event>` for SessionStart, UserPromptSubmit, Stop, StopFailure,
  Notification, PreCompact and SessionEnd. The user's global `~/.claude/settings.json` is never
  edited.
- `airship hook` is inert unless `AIRSHIP_UNIT` names a unit on this host whose state records
  this session id (or is still `starting`). It reads the native payload on stdin, normalizes it
  through the adapter, updates unit state, and writes the runtime's native JSON response. It
  always exits 0 (errors go to `logs/airship.log`) and is exempt from the envelope.
- Codex units have no hooks in v1; the tick and screen observation cover them.

### 3.3 Tick
Installed by `init` through `host/scheduler.py` (launchd on macOS, systemd user timer on Linux,
cron fallback). Both entries take the per-host tick lock, so they never overlap.

| Entry | Period | Duties |
|---|---|---|
| `airship tick --fast` | 60 s | one `list-panes` + one capture per hook-less pane (Codex, adopted, watched agent panes); deliver queued answers and outbox through the ready gate; dialog/blocked detection; notification dedupe; pending `--apply idle` restarts |
| `airship tick` | 10 min (config) | per unit: skip moving or mid-refresh units; restart exited `restart`-capable units; deliver queued answers and outbox through the ready gate; run framework tick checks; sweep dead oneshot panes to history; framework `status.collect`; move GC (auto-resume orphaned drivers, pre-fence self-heal, reservation TTL, retention) |

### 3.4 Detached helpers
Spawned with `util.spawn_detached` (double fork, `start_new_session`, stdin `/dev/null`, cwd
`$AIRSHIP_HOME`, output to a log file). They never write to a pipe a client holds.

| Helper | Spawned by | Ends when |
|---|---|---|
| runtime sign-in `airship _sign-in <runtime> <attempt>` | `runtimes sign-in` | native login completes, is cancelled, or expires within 10 minutes; native output is classified, never logged |
| clear watcher `airship _clear <unit>` | Stop hook, after the handoff file lands | `/clear` sent and resume delivered, or timeout/give-up |
| move driver | `airship move` (always detached; foreground only follows `events.jsonl`) | move terminal |
| move host jobs `airship _move export\|prepare\|commit <id>` | the driver, on source/destination | job state recorded |
| adopt reparent `airship adopt … --wait S` | app or CLI | adopted or timed out |

### 3.5 tmux server
- The `-L airship` server on each host is started only by `airship server ensure` (run before
  every `new-session`): an existing server → nothing; a registered service (LaunchAgent, systemd
  user unit, or the app's `--tmux-server` helper on macOS) → kickstart it; otherwise double-fork
  `tmux -L airship -D` and record `hosted_by: "cli"`.
- The service only runs `tmux -L airship -D`. It starts no sessions.
- Native runtime authentication status and sign-in workers use `run-shell` on the existing managed
  server so their service bootstrap and environment match units. Probes never ensure a server or
  create a pane. No server means the caller's context; a failed managed-context probe is unknown,
  without shell fallback. Native status output is captured in memory and discarded after classification.
- airship never starts or configures a foreign tmux server.

### 3.6 Concurrency
All shared files are written under `fcntl.flock` via `store.py`. Lock scopes:

| Lock | Guards |
|---|---|
| `state/<unit>.json.lock` | unit state, the move lease, refresh phase |
| `decisions/.lock` | decision create/answer/deliver/park |
| `state/tick.lock` | one tick (fast or full) at a time per host |
| `state/placement.lock` | capacity checks + reservations on one host |
| `moves/<id>.lock` | every op on one move on one host |
| `state/notified.json.lock` | notification dedupe |

Every operation reachable from more than one context (hook, tick, watcher, CLI, move job) is
idempotent and re-checks state under the lock right before acting.

### 3.7 Optional mobile bridge

`airship mobile serve --operator --https-origin URL [--port N]` is an explicit opt-in
exception to the short-lived CLI process model. It runs in the foreground on IPv4 loopback
only, with no scheduler, service installation or automatic startup. A trusted HTTPS reverse
proxy supplies TLS; the native client accepts HTTPS only and rejects redirects. The bridge
stops on Ctrl-C or SIGTERM, draining bounded in-flight work. Its HTTP adapter lives at L7 in
`cli/mobile.py` and invokes only five existing CLI operations in bounded subprocesses, with
closed stdin, discarded stderr and no retries. It does not access runtimes directly or add
core policy. The private runner seam supports tests with fake CLI results.

Every request needs the 256-bit bearer credential in `mobile.token` (owner-only regular file,
0600). The token never appears in events, envelopes, HTTP logs or subprocess arguments.
Requests enforce the configured HTTPS authority or the exact loopback upstream authority,
reject Origin and browser fetch metadata, and expose no CORS. Framing, bodies, subprocess
output, deadlines and concurrency are bounded. The route contract and foreground setup are
in `docs/mobile.md` and `docs/protocol.md` (Optional mobile HTTP transport). Agent callers must never start this bridge;
managed callers are refused by the ordinary operator guard, even with `--operator`.

---

## 4. Transport and hosts

### 4.1 Inventory and controller
- `config.json` holds the inventory (`hosts{}`) and lives on the **controller**: the one host per
  install that the operator runs config commands from (`self` in config). Every other host is a
  **worker** with only `host.json`; config-changing commands there exit 6 `not_controller`
  (`config.md` §1).
- With no config at all, airship runs as an implicit single host `local`. A single host never
  needs ssh.
- `init` and the first `host add` persist a machine-derived controller id. `local` is only
  the unconfigured placeholder. Existing controllers named `local` migrate on `init`,
  `host add` or `host deploy`; `host deploy all` pushes the new identity to every worker.
- On a worker, `--host all` omits a controller without an SSH alias. It remains visible
  in the inventory and controller-only command hints. Configured SSH routes still report failures.
- `host add`, `host deploy`, `host set`, `config set|push` and `models use|ctx` push each host its
  `host.json`: its own section, its permission policy, the resolved settings, and a copy of the
  inventory so `--host auto`, `--host all` and moves work from worker hosts (`config.md` §5).

### 4.2 Remote calls
- `ssh -o BatchMode=yes -o ControlMaster=auto -o ControlPath=$AIRSHIP_HOME/run/cm-%C
  -o ControlPersist=10m <alias> .airship/bin/airship <argv>` with `AIRSHIP_FORWARDED=1`,
  `AIRSHIP_CALLER`, `AIRSHIP_CLIENT` (set as `VAR=value` prefixes in the remote command string, since
  ssh does not forward the environment) and `--json` (socket path fallback: `config.md` §8.1). Remote paths are always relative to the ssh login dir (`$HOME`); a quoted `~` does
  not expand.
- Connection details (user, port, keys, jump hosts) live only in `~/.ssh/config`.
- Non-login ssh lacks the user's PATH: `host/platform.setup_env()` prepends common tool prefixes
  plus config `extra_path` before any subprocess runs.
- The wrapper `~/.airship/bin/airship` is a `sh` script that execs an absolute Python ≥3.12
  path (found at deploy) on `~/.airship/lib/airship.pyz`.

### 4.3 Result classification
Every remote call returns one of: `ok`, `refused` (definite, nothing done), `failed` (definite,
the step failed), `unknown` (ssh error, timeout, broken pipe). Only moves retry `unknown`; other
commands surface it as exit 7.

### 4.4 Byte streams
`transport.pipe(src, src_argv, dst, dst_argv)` connects one host's stdout to another's stdin
through the controller (move bundles). Hosts never reach each other directly. When either end
is local, it is one hop.

### 4.5 The app
The app only runs the local `airship … --json`. Its status feed is one long-lived
`airship status --host all --watch --interval 5 --json` process. Its terminal runs
`airship attach <host:unit>` (the CLI execs tmux locally or `ssh -t` remotely).
A secondary plain-shell window uses `airship attach <host:unit> --shell`; the CLI selects
the login shell and working directory on the target host. The app never
calls tmux or ssh itself, except the `--tmux-server` launchd helper that parents the local
`tmux -L airship -D` (macOS privacy attribution; see `tmux-and-decisions.md` §2.2).

---

## 5. State layout under `AIRSHIP_HOME`

Default `~/.airship`, mode 0700. Every path is produced by `paths.py`; no other module builds
a path under the home.

```
~/.airship/
  config.json                 controller only: inventory, defaults, models, framework, notify, tick, moves
  host.json                   this host: id, policy (permissions), inventory copy; written by the push
  install.json                every file airship wrote outside the home (reversed by uninstall)
  audit.jsonl                 operator actions (answer, dialog --choose, permission changes, …)
  mobile.token                optional mobile bridge bearer credential (0600; never printed)
  events.jsonl                notification events with per-host `seq` (app, desktop, notify.command)
  run/                        ssh ControlMaster sockets (cm-%C); private sign-in input FIFOs (removed on completion)
  bin/airship                 sh wrapper (absolute python ≥3.12 + lib/airship.pyz)
  lib/airship.pyz             the zipapp
  lib/frameworks/<name>/      built-in frameworks extracted from the zipapp (default, none); core-managed
  frameworks/<name>/          user frameworks (framework new / eject)
  frameworks/.synced/<name>@<digest>/   framework chains synced from a controller
  state/
    <unit>.json               unit state (locked): role, caps, runtime, session_id, model, effort,
                              ctx_limit, permission, phase, move lease, outbox, …
    framework/<name>/<hook>.<id>.json   framework hook state blobs (≤64 KB)
    plugins/<digest>/         generated Claude plugin dirs (framework skills)
    caps.json                 per-CLI-version capability probes
    start-counter.json        locked sequences for unnamed starts (dry runs never advance)
    roster.json               model rosters (10 min)
    tools.json                runtime/tool checks (10 min)
    sign-in/<runtime>.json    classified native login attempt, deadline and state
    activity.json             activity caches (codex rollout per pane, question tails)
    notified.json             notification dedupe keys
    app_seen.json             last time an app client read this host's status
    hosts.json                controller only: push bookkeeping (pushed_at, digest, stale)
    repo-trust.json           repos whose .airship executables may run
    tick.lock  placement.lock
  units/<unit>/               per-unit files; carried whole by moves
    spec.json                 launch spec (resumable)
    launch.sh                 generated launcher (runtimes.md §3.1)
    settings.json             Claude per-session hooks settings
    brief.md                  rendered brief (Claude --append-system-prompt-file; Codex developer_instructions)
    handoff.md                refresh handoff (default handoff_path)
    exec.json                 sessions recorded by `airship exec`
    runner.json  result.json  runner checkpoints and outcome (opaque to core except result.json)
    prompts/  logs/
  decisions/<id>.json         one file per decision
  history/<id>.json           closed sessions (resumable)
  transcripts/<digest>.json   retained unit/runtime/session ownership references
  state/search.sqlite3        derived normalized transcript versions and search snapshots
  moves/                      <id>.src.json · <id>.dst.json · <id>.drive.json · <id>.events.jsonl ·
                              <id>/ (bundle or staged copy) · <id>.partial/ · <id>.lock · <id>.<op>.log ·
                              retained/<id>/
  repos.json                  host repo index: repo identity → checkout paths (written by start/adopt/prepare)
  repos/<host>/<owner>/<repo>.git   airship-owned bare mirrors
  worktrees/<repo>/<unit>/    airship-owned worktrees (same absolute path on every host for the same user)
  workspaces/<unit>/          landed non-git workspaces when the home-relative path is taken
  uploads/<UTC stamp>-<hex>/  files copied here by `airship upload` (one dir per upload; removed after 7 days)
  jobs/                       app-managed logs of detached client jobs (adopt --wait, …)
  logs/airship.log  logs/framework.log  logs/clear-<unit>.log
```

Rules:
- `store.write_json` = write tmp → fsync file → rename → fsync dir. Every state write uses it.
- tmux pane options (`@airship_*`) are a recoverable index of unit state; `doctor --repair`
  rebuilds missing state files from them. The state file is authoritative.
- Files airship writes **outside** `AIRSHIP_HOME` are limited to the list in `config.md` §8.1
  (scheduler entries, the tmux server service, folder-trust entries in `~/.claude.json`, the
  optional skill, bundled user-level terminfo, the `~/.local/bin` symlink, owned worktree metadata and `airship/*` refs in user
  repos, carried session transcripts). Each is recorded in `install.json` when written; `init`
  lists them and `uninstall` reverses them.

---

## 6. Unit and capability model

### 6.1 Unit
A unit is one managed tmux session on the `airship` server (or one adopted pane on a watched
server), plus `state/<unit>.json` and `units/<unit>/`.

- **Name**: `^[A-Za-z0-9][A-Za-z0-9_-]{0,39}$`, unique per host across roles. The tmux session
  is named exactly the unit name; its single window is named after what runs in it. Reserved
  names: `all auto local check ls show wait resume cancel rollback run stop reap`.
- **Target**: `[host:]name`. Without a host, the current host, then a unique match across the
  inventory (exit 9 if ambiguous).
- **Origin**: `launched | adopted | moved`.
- **Process kind** (what runs in the pane):

| Kind | Runs | Activity source | On move |
|---|---|---|---|
| `session` | an interactive runtime TUI (`claude`, `codex`, `stub`) | hooks → native session record/rollout → screen | resume by exact session id |
| `runner` | a framework runner (re-entrant program); its agent steps use `airship exec` (headless, resumable) | `result.json`, exec records, screen | restart with `AIRSHIP_RESUME=1`; skips completed steps |
| `command` | `lane run -- argv` | screen only; always idle | `on_move: restart` re-runs the argv with mapped paths, or `refuse` |

`command` is not a runtime adapter (v1 has only `claude`, `codex` and `stub`). It can never be an
orchestrator and never asks.

### 6.2 Roles and capabilities
Core logic reads **only** capability flags, never role names.

| Role | refresh | inbox | restart | oneshot | may_ask | Default process kind |
|---|---|---|---|---|---|---|
| `orchestrator` | ✓ | ✓ | ✓ | | ✓ | session |
| `lane` | | | | ✓ | never | runner or command (session allowed) |
| `agent` | | | | | | session |

- `start --cap +refresh,+inbox,+restart` may add caps to an `agent`. `may_ask` can never be added
  to a lane; `ask` from a lane pane is refused even with `--as`.
- Framework roles (`build`, `review`, …) compile to one of these three base roles via
  `framework/roles.py`; framework metadata is stored as tags (`@airship_tag_<k>`, `tags{}` in
  JSON).

### 6.3 Activity
`starting working needs_you asked idle shell running refreshing stopped done failed moving unknown`.
Derived in `core/activity.py` from: exit line or dead pane → `stopped|done|failed`; refresh
phase → `refreshing`; move lease → `moving`; adapter `blocked()` (dialog, permission, trust,
login) → `needs_you`; open decisions → `asked`; else adapter `observe()` (`unknown` when nothing
is readable).

### 6.4 Per-unit settings resolved at launch (on the host that runs the unit)
- **Permission mode**: the host's mode (`ask` default, `auto`, `unattended`); a unit may only be
  stricter. Adapters always pass the mode flag explicitly. On a move the destination host's
  policy wins. Detail: `config.md` §6.
- **Model / effort / ctx limit**: `core/models.py` resolution chain (flag → tier → host overlay →
  role default → runtime default → none). With nothing configured airship passes no model flag;
  the runtime uses its own default. No model id appears in core or the default framework.
  Detail: `config.md` §7.
- **Framework identity** the unit launched with (`@airship_framework`), kept for its hooks.

---

## 7. Package layout and public interfaces

Layers (a module may import only from its own layer or lower ones):

```
L0 basics     errors paths util store model context
L1 env        config inventory transport host/*
L2 adapters   runtimes/*            (never import core, framework, moves)
L3 repo       repo/*
L4 framework  framework/*           (never import core or moves)
L5 services   core/*  moves/*       (moves imports core; core reaches moves only through
                                     moves.api, imported lazily)
L6 install    install/*
L7 cli        cli/*
```

Library modules never print and never call `sys.exit`. They return values or raise
`AirshipError`. Only `cli/main.py` writes envelopes and exit codes. Every command handler has
the signature `def cmd_<x>(ctx: Ctx, a: argparse.Namespace) -> dict` (the dict becomes `data`).

```
airship/
  __init__.py          VERSION, SCHEMA = "airship/v1", FRAMEWORK_API = 1, MOVE_API = 1
  __main__.py          sys.exit(cli.main.main())
```

### L0 basics
| Module | Public interface |
|---|---|
| `errors.py` | `EXIT: dict[str,int]`; `class AirshipError(kind, message, *, code=None, hint=None, details=None)` with `.exit_code`, `.to_json()`; helpers `usage() not_found() not_ready() refused() no_capacity() unreachable() ambiguous() internal() confirmation_required()` |
| `paths.py` | `home() config_file() host_file() mobile_token_file() state_dir() start_counter() unit_dir(name) decisions_dir() history_dir() moves_dir() logs_dir() frameworks_dir() builtin_frameworks_dir() worktrees_dir() uploads_dir() mirrors_dir() repos_index() events_file() audit_file() bin_wrapper() zipapp() self_argv() ensure_layout()` |
| `util.py` | `Proc(rc,out,err)`; `run(argv,*,timeout,input,env,cwd)`, `run_to(argv,path)`, `spawn_detached(argv,log_path)`, `now()`, `sleep(s)`, `log(msg)`, `one_line`, `safe_name`, `parse_tokens("350k"\|"70%")`, `iso_epoch`, `ago`, `version_tuple`, `sha256_file`, `path_digest` (content + mode, or `link:`), `tail_text` |
| `secrets.py` | `validate_id`, `get`, `set_`, `remove`, `available`, `redact`: host-local Keychain/file credentials; values never enter argv or diagnostics |
| `store.py` | `read_json(path, default)`, `write_json(path, data)` (fsync'd), `locked(path)` ctx manager, `update_json(path, fn)` (locked read-modify-write), `append_jsonl(path, obj)`; `sqlite_index(path)` (private transactional derived index, bounded writer wait) |
| `model.py` | dataclasses shared by every module (each with `to_json/from_json`): `Caps`, `ROLE_PRESETS`, `PaneRow`, `Unit`, `UnitSpec`, `LaunchSpec`, `LaunchPlan`, `PaneView`, `Observation`, `Blocked`, `Activity`, `Decision`, `HistoryRecord`, `Check`, `Report`, `Capacity`, `Caller`, `HostConfig`, `Envelope`; constants `ROLES`, `ACTIVITIES`, `PERMISSION_MODES = ("ask","auto","unattended")` |
| `context.py` | `Ctx(cfg, host_id, json, dry_run, forwarded, emit)` with cached `caller`, `fw`, `host` |

### L1 environment
| Module | Public interface |
|---|---|
| `config.py` | `Config`; `load(path=None)` (missing → implicit single host `local`), `save`, `validate(raw) -> list[str]`, `get(cfg,key)`, `set_(cfg,key,value)`, `unset`; `cmd_config_get/set/unset` |
| `inventory.py` | `self_id()`, `hosts(cfg)`, `get(cfg, ref)` (id, label or ssh alias), `parse_target(s, cfg, default_host)`, `is_local(cfg, host_id)`, `host_doc(cfg, host_id)` |
| `transport.py` | `call(cfg, host, argv, *, timeout, input) -> Envelope` (local = in-process `cli.main.dispatch`), `stream(…, on_event, input, cancel)` (a queue keeps remote stdin open for control lines; a cancellation event reaps the stream), `fanout(cfg, hosts, argv) -> dict[str, Envelope]`, `pipe(cfg, src, src_argv, dst, dst_argv)`, `ssh_argv(cfg, host, argv, *, tty)`, `ping(cfg, host)`, `classify(result) -> ok\|refused\|failed\|unknown` |
| `host/tmux.py` | `Server` (the airship socket; full API: `running ensure panes pane has_session new_session respawn kill_session kill_pane rename_session set_tags set_window_opts capture send_text send_key display start_command environment attach_argv`); `ForeignServer` (read-only: `list-panes`, `capture-pane`, `display-message -p`, `show-options -pqv`); `AdoptedPane` (write handle for one adopted pane); `managed()`, `watched() -> list[ForeignServer]`, `resolve_socket(name_or_path)`, `version()`; every call passes `-L` or `-S` |
| `host/_context.py` | Internal bounded probe and detached job helpers in the existing managed server context; in-memory stdout capture, no panes or server creation |
| `host/server.py` | `ensure()`, `rehost(owner)`, `status() -> dict` (socket, pid, `hosted_by`, `rehost_pending`); launchd / systemd / cli hosting; server options set once after start |
| `host/procs.py` | `proc_table()`, `proc_tree(root, procs)`, `ancestors(pid, procs)`, `proc_cwds(pids)`, `open_files(pids, match)`, `listening_ports(pids)`, `kill_pids(pids, grace)`, `pid_alive(pid)`, `arg_value(args, *flags)` (macOS `lsof`, Linux `/proc`) |
| `host/filewatch.py` | `FileWatch`: kqueue/inotify growth notifications, stdin EOF and bounded fallback waits |
| `host/platform.py` | `os_name()`, `setup_env(cfg)`, `base_path(extra)`, `metrics()`, `mem_free_pct()`, `disk_free_gb(path)`, `case_insensitive(path)`, `login_shell()`, `shell_command(cmd, login=True)`, `python_status() -> Check`, `power_status(*, login=False) -> dict` (macOS power, battery, FileVault and optional automatic-login facts; unreadable values are `None`, other OSes return `{}`) |
| `host/scheduler.py` | `backend()`, `install(argv_by_period) -> list[str]`, `uninstall() -> list[str]`, `status()` |

### L2 runtime adapters (contract in `runtimes.md`)
| Module | Public interface |
|---|---|
| `runtimes/__init__.py` | `get(name) -> Runtime`, `names(include_stub=False)` (`["claude","codex"]`), `detect(args) -> str\|None`; `cmd_runtimes_ls` |
| `runtimes/setup.py` | Runtime-specific setup steps and credential-free remote health probe |
| `runtimes/base.py` | `RuntimeCaps(hooks, session_id_at_launch, refresh_mode, exec_mode, idle_resume, roster_source, interrupt=False)`, `ToolCheck`, `ModelInfo`, `LaunchSpec`, `LaunchPlan`, `Observation`, `Blocked`, `SessionRef` (including preflight carry warnings), `ExecEvent`, `Unsupported`, `undo_import(item)` (reverse imported metadata); the `Runtime` Protocol exactly as listed in `runtimes.md` §2 (`check detect probe roster commands context_window observed_window efforts permission_argv launch resume parse_exec_line session_id transcript transcript_source transcript_parser hook_settings normalize_hook hook_response observe blocked dialog_key idle_reason ready_for_input ctx_tokens refresh_text clear_text send submitted interrupt session_ref session_quiescent export_session import_session carry_strategy verify_resumed verify_session_files last_step parse_observed blocking_screens`) |
| `runtimes/commands.py` | bounded metadata control exchange, frontmatter hints and 30-second host-local command cache; no user turns |
| `runtimes/claude/commands.py` | SDK initialization command metadata plus local source annotations |
| `runtimes/codex/commands.py` | native `skills/list`, TUI built-ins and legacy prompt metadata |
| `runtimes/usage.py` | private runtime-neutral usage normalization and incremental JSONL input |
| `runtimes/claude/usage.py` | local transcript token accounting and sanitized statusline quota observations |
| `runtimes/claude/statusline.py` | per-unit quota collection and user statusline chaining |
| `runtimes/codex/usage.py` | local rollout limits and session token totals |
| `runtimes/transcript.py` | `Parser`, `Reader`, `bounded`: shared incremental JSONL and normalized event mechanics; runtime parsers live in each runtime subpackage |
| `runtimes/screen.py` | pure parsers: `undimmed input_draft last_line busy_hint question_tail options` |
| `runtimes/caps.py` | per-CLI-version capability probes, cached in `state/caps.json` |
| `runtimes/claude/` | `adapter.py` (`Claude`), `dialogs.py` (screen strings), `roster.py` (alias/settings/observed/config sources), `session.py` (`project_key pid_session transcript ctx_tokens last_assistant_text trust_folder settings_for` + hook payload mapping) |
| `runtimes/codex/` | `adapter.py` (`Codex`, `size_window`), `dialogs.py`, `roster.py` (`codex debug models` → `models_cache.json`), `providers.py` (custom provider config overrides), `session.py` (`select is_rollout open_rollouts rollout_path ctx_tokens turn last_step`) |
| `runtimes/stub/` | `adapter.py` (honours every flag and hook; directives in `runtimes.md` §15), `tui.py` (`airship _stub-tui`; `--emulate claude\|codex` is the fake CLI the test harness puts on PATH) |

Core never branches on a runtime name: anything that differs per runtime is an adapter method or
a `RuntimeCaps` flag.

### L3 repo
| Module | Public interface |
|---|---|
| `repo/git.py` | `git(root, *args)`, `out(root, *args)`, `z(root, *args)` (NUL-split), with `GIT_TERMINAL_PROMPT=0` |
| `repo/identity.py` | `identity(root) -> {roots[], remotes{}, upstream_remote, default_branch, name}`, `normalize_url(url)`, `default_branch(repo)` (from `refs/remotes/<r>/HEAD`, never a literal) |
| `repo/checkout.py` | `register(root)` (writes `repos.json`), `resolve(ctx, ident) -> path\|None` (config → index → same home-relative path → mirror), `ensure_mirror(ctx, ident, bundle=None)`, `can_reach(url)` (cached `ls-remote` probe), `branch_holder(repo, branch)` |
| `repo/worktree.py` | cwd strategies `caller \| repo \| worktree \| none`: `prepare(ctx, strategy, opts) -> (cwd, owns)`; owned worktrees under `worktrees/<repo>/<unit>`; `remove_if_unchanged(path, digest)` |

### L4 framework (contract in `frameworks.md`)
| Module | Public interface |
|---|---|
| `framework/model.py` | `Framework`, `RoleDef`, `TierTable`, `RefreshPolicy`, `TickCheck`, `StatusHook`, `MoveHooks`, `SkillDef`, provenance |
| `framework/loader.py` | `load(cfg, repo=None) -> Framework` (search path, `extends`, config overrides, repo overlay, merge rules; missing/invalid → `none` + warning), `identity(fw)`, `extract_builtins()`, `validate(path, deep, strict) -> Report`, `describe(fw, cfg) -> dict`, `new(name, extends, blocks)`, `eject(name, to)`, `sync(cfg, host)`; `cmd_framework_*` |
| `framework/exec.py` | `call(fw, entry, hook, input, *, timeout) -> dict` (JSON in/out, `.py` via `sys.executable`, process group killed on timeout, stderr → `framework.log`, failure policy per hook) |
| `framework/render.py` | `render(template, ctx) -> str` (`{{a.b}}`, `#if/#unless/#each`; strict) |
| `framework/roles.py` | `compile_role(ctx, role, ref, flags) -> UnitSpec` (runs `role.resolve`); `cmd_lane`, `cmd_role_ls` |
| `framework/tiers.py` | `effort_for(fw, tier, runtime)`; `cmd_tiers_ls` |

### L5 services: core
| Module | Public interface |
|---|---|
| `core/state.py` | `get(name)`, `update(name, **kw)`, `mutate(name, fn)`, `delete`, `rename`, `names()`; `lease(name, move_id, role, phase)`, `release_lease(name)`, `leased(name) -> dict\|None` |
| `core/units.py` | `list_units(role=None, poll=None)`, `find(name)`, `start(ctx, spec, *, resume, prompt, allow_shared_worktree=None) -> Unit` (the single launch path; the CLI start handler passes its explicit shared-worktree override, while internal callers keep workspace semantics; also used by restart, history resume, adopt reparent and move resume/rollback as `start(ctx, spec, resume=sid, prompt=…)`), `stop`, `restart`, `close`, `rename`, `set_auto`, `wait_until`, `peek`, `show`, `refuse_if_moving(u)`; `cmd_start cmd_stop cmd_restart cmd_close cmd_rename cmd_auto cmd_show cmd_peek cmd_wait cmd_attach cmd_lane_run cmd_set` |
| `core/usage.py` | `host_usage(ctx)`, `cmd_usage`: local snapshots and retained session token totals |
| `core/search.py` | `cmd_search`: bounded derived transcript index, immutable result snapshots and multi-host keyset pagination |
| `core/transcript.py` | `cmd_transcript`: session-scoped pagination, full events and read-only incremental following |
| `core/oneshot.py` | `airship exec`: headless agent step for runners (`--key` resumable, host permission policy applied, records `exec.json`, denials); `cmd_exec` |
| `core/adopt.py` | `adopt(ctx, pane_ref, *, name, role, mode, wait, force) -> Unit` (in-place or reparent), `release(ctx, name)`; `cmd_adopt cmd_release` |
| `core/others.py` | `other_rows(poll) -> list[dict]` (non-unit panes on the airship server and watched servers; capture budget) |
| `core/history.py` | `records()`, `get(id)`, `archive(u, …)`, `close(u, …)`, `sweep(units)`, `resume(ctx, id)`, `forget(id)`; `cmd_history_* cmd_reap` |
| `core/activity.py` | `Poll.take()` (one process table + pane list + memoized screens per invocation), `Poll.view(row) -> PaneView`, `unit_activity(u, pv, st, asks) -> (Activity, Observation)`, `pane_activity(pv)` |
| `core/status.py` | `host_status(ctx, brief=False)`, `status(ctx, hosts)`, `watch(ctx, hosts, interval)`, `unit_json(u, act, obs)`; `cmd_status cmd_ls` |
| `core/placement.py` | `capacity(ctx, host) -> Capacity`, `fits(cap, role, weight)`, `place(ctx, role, weight, *, want, prefer, need_tags)`, `reserve(…)`/`release_reservation(…)`, `plan_evacuation(units, caps, src, cfg)` (pure) |
| `core/policy.py` | caller identity and rules: `caller() -> Caller` (pane option, then process ancestry, then `AIRSHIP_UNIT`, then forwarded `AIRSHIP_CALLER`, else external; `cli.md` §4.1), `require_operator(ctx, flag)`, `asker_for(ctx, as_label)`, `forbid_forgery(text)`, `audit(ctx, command, args, result)`; `cmd_whoami` |
| `core/permissions.py` | `effective_mode(host, unit_request)`, `resolve_launch(host, unit_request, allow, access=None)` (resolved mode and role narrowing), `confirm_phrase(mode, host)`, `change(ctx, host, mode, confirm, apply)`, `plan_apply(units, from_, to, apply)`, `drift(cfg, host_doc)`; `cmd_host_permissions` (the `host permissions` read; `host set` calls `change`) |
| `core/providers.py` | provider metadata commands, explicit model discovery, host key availability and the internal execution helper |
| `core/commands.py` | `cmd_commands(ctx, a)`: host-local unit command catalog; delegates discovery to its adapter |
| `core/models.py` | `resolve(ctx, role, runtime, flags) -> {model, effort, ctx_window, ctx_limit, sources}`, `validate_effort`, `parse_ctx_limit`, `roster(ctx, runtime, refresh)`; `cmd_models_ls cmd_models_defaults cmd_models_use cmd_models_ctx` |
| `core/decisions.py` | `ask(ctx, question, rec, options, context, as_label)`, `open_()`, `get(id)`, `answer(ctx, id, text, accept, choose, operator)`, `accept_all`, `answer_message(d)` (`[answer <id>] Q: … — A: …`), `pending_answers(unit)`, `mark_delivered`, `park(unit, move_id)`, `unpark(ids)`, `install_parked(files)`, `wait(id, timeout)`; `cmd_ask cmd_answer cmd_decisions_ls cmd_decisions_get cmd_decisions_resolve` |
| `core/delivery.py` | `ready(u, pv) -> ""\|reason` (the only gate before typing, in order: running, not moving, not refreshing, no dialog, not busy, no undimmed draft; `runtimes.md` §7), `claim(unit)`/`revert`, `send(ctx, name, text, queue, *, draft=False, attachments=None)`, `deliver_answers(name, ds)`, `flush_outbox(name)`; `cmd_send cmd_dialog cmd_interrupt` |
| `core/queue.py` | `cmd_queue`: revision-checked list/edit/cancel/reorder of the outbox, sharing delivery’s unit lock; pending, delivering, delivered and unknown outcomes |
| `core/hooks.py` | `handle(runtime, event, payload) -> dict\|None`; `cmd_hook` (no envelope, exit 0) |
| `core/refresh.py` | `on_session_start(name, payload)`, `on_stop(name, payload)`, `request(ctx, name)`, `clear_watch(name)`, `busy(name)`; built-in handoff/resume text; `cmd_refresh cmd__clear` |
| `core/tick.py` | `tick(ctx, fast=False, dry=False) -> list[dict]`; `cmd_tick` |
| `core/attachments.py` | controller staging, bounded typed host references, runtime capability checks and native transcript receipt joins |
| `core/uploads.py` | `upload(cfg, host, files, dry_run)` (local host: absolute inputs, nothing copied; remote: one tar stream to `_upload`), `pack(sources, names)`, `receive(stream)` (safe extract into a new `uploads/<stamp>-<hex>/`), `sweep(now)` (7-day retention); `cmd_upload cmd__upload` |
| `core/notify.py` | `emit(kind, title, body, *, unit, host, fingerprint, quiet)` (dedupe → `events.jsonl` → desktop → `notify.command`) |

### L5 services: moves (detail in `moves.md`)
| Module | Public interface |
|---|---|
| `moves/api.py` | the only surface core imports (lazily): `unit_move_fields(name)`, `on_tick(ctx)`, `host_moves(ctx)` |
| `moves/records.py` | src/dst state machines, `transition(rec, to)` (raises on illegal edges), per-move flock, driver lease, `events.jsonl` |
| `moves/checks.py` | pure check functions over facts, the check catalogue, verdict, human render |
| `moves/facts.py` | `source_facts`, `dest_facts` (cached tool/login facts), "have" tips |
| `moves/workspace.py` | classify (`git-owned git-sole git-shared dir none`), snapshot, land, branch rules, verify, release/abort hashing + salvage |
| `moves/carry.py` | ignored-file selection, `SKIP`, caps, tar build/extract (`filter="data"`), symlink remap, case-collision probe |
| `moves/deps.py` | `DETECTORS`, mirror rule, toolchain/direnv, login-shell runner; also backs `airship _rehydrate` |
| `moves/freeze.py` | process classification, `IRREVERSIBLE`, blockers, strays, containers, ports, kill + confirm dead |
| `moves/hostops.py` | `_move <op>` handlers: lock → load → idempotency check → act → transition; detached job runner |
| `moves/driver.py` | stateless driver loop over the resume decision table, transport retry, lease, detach; `cmd_move` and `move` subcommands |
| `moves/stream.py` | `send`/`recv` tar stream over `transport.pipe` (fake in tests) |
| `moves/prompt.py` | resume and rollback prompts, `map_path` |
| `moves/evacuate.py` | evacuation plan (pure) + reserve + parallel drivers + exit rollup; `cmd_evacuate` |
| `moves/gc.py` | tick duties: auto-resume orphaned drivers, pre-fence self-heal, reservation TTL, retention |

### L6 install
| Module | Public interface |
|---|---|
| `install/init.py` | `init(ctx, framework, permissions, confirm)`: layout, built-ins, scheduler, tmux service, config; returns every file written outside the home |
| `install/doctor.py` | `doctor(ctx, mesh, canary, repair) -> Report` |
| `install/uninstall.py` | `uninstall(ctx, keep_data)` |
| `install/host_setup.py` | `setup_prompt`, `preflight`, `propose`, `approve`; read-only setup brief and unregistered checks, typed decision, operator add/deploy and health answer |
| `install/hosts.py` | `add`, `ls`, `show`, `check`, `deploy` (find remote Python ≥3.12, copy zipapp, write wrapper and `host.json`, remote `init --host-mode`), `set_`, `rm` |
| `install/terminfo.py` | private bundled terminfo compilation, user-level publication and ownership recording |
| `install/skill.py` | `install(ctx, target)` (`claude`, `codex`, `print`) |
| `install/tour.py` | `tour(ctx, runtime="stub")`: throwaway orchestrator + lane + decision + answer, then cleanup |

### L7 cli (detail in `cli.md`)
| Module | Public interface |
|---|---|
| `cli/catalog.py` | `CommandSpec(path, summary, args, handler, effects, agent_safe, scope, streaming, envelope, output_schema, exits, internal)`, `COMMANDS`, `build_parser()`, `find(path)`, `to_json(ctx)`; `cmd_commands cmd_help cmd_schema` |
| `cli/main.py` | `main(argv) -> int`, `dispatch(argv, ctx_overrides) -> Envelope`; `cmd_version` |
| `cli/envelope.py` | `ok(command, host, data, warnings)`, `fail(command, host, err)`, `event(command, host, ev)`, `write(env, json_mode, renderer)` |
| `cli/text.py` | `RENDERERS` (text mode: results to stdout; progress, warnings and errors to stderr; `cli.md` §1.3) |
| `cli/guide.py` | `render(ctx, for_, fmt)` (`md \| skill \| agents-md`); `cmd_guide` |
| `cli/mobile.py` | `cmd_mobile_serve(ctx, a)`; foreground loopback HTTP adapter with an injectable private bounded CLI runner (§3.7) |

### Data and repo-level files
```
airship/data/schemas/*.json        envelope, status, unit, other, decision, history, move report,
                                   manifest, config, host, framework
airship/data/guide.md.tmpl         rendered by `guide` with live hosts, roles, tiers
airship/data/mechanics.md.tmpl     core brief prepended for managed units
airship/data/frameworks/{default,none}/
docs/                              protocol.md (wire contract), cli.md (generated), frameworks.md,
                                   runtimes.md, multi-host.md, moves.md (generated tables), security.md
docs/spec/                         these specs
integrations/claude-plugin/  .claude-plugin/marketplace.json
app/                               Swift package (see app.md)
packaging/                         build_zipapp.py, Homebrew formula template, SHA256SUMS
tests/                             fakes/ unit/ fixtures/ e2e/ docker/ (see testing.md)
install.sh  Makefile  LICENSE (MIT)  THIRD_PARTY_NOTICES.md  README.md  AGENTS.md  CLAUDE.md
```

---

## 8. Cross-cutting contracts

### 8.1 Envelope
```json
{"schema":"airship/v1","ok":true,"command":"status","host":"studio","data":{},"warnings":[]}
{"schema":"airship/v1","ok":false,"command":"start","host":"box-a",
 "error":{"kind":"no_capacity","code":"no_heavy_slot","message":"…","hint":"…","details":{}}}
```
JSON mode: stdout carries only JSON. Text mode: results on stdout; progress, warnings and errors on stderr (`cli.md` §1.3). `AIRSHIP_JSON=1` makes `--json` the default. Exempt from the
envelope: `hook` (native runtime JSON), `attach` (execs tmux), `_stub-tui`, `_move send|recv`
(raw bytes).

### 8.2 Exit codes (global; `cli.md` §3 owns the `error.code` registry and per-command lists)
| Exit | kind | Meaning |
|---|---|---|
| 0 | ok | |
| 1 | internal | bug or unexpected failure |
| 2 | usage | bad arguments; `confirmation_required`; `operator_flag_required`; `invalid_effort`; ctx limit out of range; ask field too long |
| 3 | no_capacity | nothing touched |
| 4 | not_found | |
| 5 | not_ready | busy, dialog, draft, not running, not submitted, unit leased by a move, decision moving, wait timeout. Retryable |
| 6 | refused | policy: lane asking, ask cap, agent answering, `[answer` forgery, operator-only, role not accepted, permissions exceed host, preflight fail, `not_managed`, version skew |
| 7 | unreachable | |
| 8 | partial | `--host all` or evacuate with mixed results; also a config push that left a host stale |
| 9 | ambiguous | |
| 10 | rolled_back | move failed; source resumed, work intact |
| 11 | frozen | move: unit running nowhere, work intact on source; `move resume` |
| 12 | release_pending | move: running on destination, source cleanup incomplete; `move resume`, never rollback |
| 13 | in_progress | move: another driver holds the lease, or `move wait` timed out |
| 14 | framework | the configured framework is broken (`framework_missing \| framework_invalid \| framework_incompatible`) and the command needs it; `framework_hook_failed`; `framework_checks_failed` from `framework validate` |

`error.code` carries the specific string (`lane_cannot_ask`, `draft_in_input`, `answer_forgery`,
`operator_only`, `needs_unattended`, `move_frozen`, …).

### 8.3 Identity and authority
- Caller resolution (`cli.md` §4.1): pane option `@airship_unit` on `$TMUX_PANE` (socket from
  `$TMUX`) → process ancestry (an ancestor is a unit's `pane_pid`) → launch hint `AIRSHIP_UNIT` →
  forwarded `AIRSHIP_CALLER` → external.
- Operator-only commands (`answer`, `dialog --choose`, permission changes, `move rollback
  --dest-down`, `evacuate --when now`, `repo trust`, `uninstall`) are `agent_safe: false` and
  refused (exit 6 `operator_only`) for any caller that resolves to a unit. External callers pass
  `--operator` (exit 2 `operator_flag_required` without it); loosening permissions takes the typed
  confirmation phrase instead; `uninstall` needs neither (it is refused only from inside a unit).
  Each attempt is appended to `audit.jsonl`.
- Answers are delivered verbatim as `[answer <id>] Q: … — A: …`. Text matching the forgery pattern
  `(?i)\[\s*answer\b` is refused everywhere else (`send`, prompts, notes, `ask` fields, tick
  actions).

### 8.4 Status
`status` is the single read model for every client. Hosts carry `metrics`, `capacity`,
`permissions`, `tmux`, `units[]`, `other[]`, `decisions[]`, `history[]`, `moves[]`, `events[]`,
`framework{}`, `usage{}` (shapes in `cli.md` §9.2). Every field is
optional for consumers; `docs/protocol.md` documents the shapes and `app/…/Model.swift` decodes
them tolerantly.

---

## 9. Contract and verification

Public interfaces are frozen in `tests/contract_signatures.json`. Change them deliberately,
then run `python3.12 -m tests.test_contract --update` and review the diff. The contract suite
also checks that documented interfaces exist, catalog handlers resolve and fakes implement
the protocols. Tests use isolated homes, disposable tmux sockets, simulated service managers
and stub runtimes; the E2E matrix covers `default`, `none` and a deleted framework.

---

## 10. Rules for contributors

1. **Names.** Only `airship`, `agentairship`, `AIRSHIP_*`, `@airship_*`, `-L airship`. No
   predecessor names, no compat aliases.
2. **Python 3.12+, stdlib only.** No third-party imports anywhere in `airship/`. The zipapp must
   run from any cwd with the interpreter named in the wrapper.
3. **No daemon.** New background work goes into the tick, a hook, or a detached helper that logs
   to a file and is idempotent. The explicit foreground mobile bridge (§3.7) is the opt-in
   exception; it installs no service.
4. **Never prompt, never block on a human.** No interactive step in any command except `attach`.
   Anything needing the operator becomes a decision, a `needs_you` state, a notification, or a
   refusal whose message is the explanation plus the exact command to run.
5. **Envelope and exit codes.** Library code raises `AirshipError`; only `cli/main.py` prints or
   exits. The mobile adapter serializes the same envelopes to HTTP sockets, with no access log.
   New error cases reuse an exit kind from §8.2 with a new `error.code`.
6. **One catalog.** Every command, flag, `agent_safe` value and output schema is declared in
   `cli/catalog.py`. Help, `commands --json`, the guide and `docs/cli.md` are generated from it;
   the drift test fails otherwise.
7. **Keep `docs/protocol.md` true.** Any new status field or command output goes there and into
   the schemas, and must be optional-tolerant in the app.
8. **Core is policy-free.** Core reads capability flags, never role names; never branches on a
   runtime name (use the adapter or `RuntimeCaps`); never references default-framework role or
   tier names, `gh`, `ASSUMED` or `BLOCKED`. The boundary lint enforces this on identifiers and
   string literals in `core/`, `runtimes/`, `moves/`, `repo/`.
9. **No model ids** in core, the default framework, docs or fixtures (placeholders only). Never
   silently substitute a model: a configured model missing from a roster is used anyway and
   flagged.
10. **Permissions.** Default mode is `ask`. Adapters always pass the mode flag explicitly. Never
    fall back to a looser mode. The destination's policy wins on a move. Bypass flags are added
    only by adapters from host policy, never by frameworks or copied from another argv.
11. **tmux discipline.** Every tmux call passes `-L` or `-S`. Foreign servers are read-only except
    through an `AdoptedPane` handle. airship never starts a foreign server. Before typing into
    any pane, pass `delivery.ready()`.
12. **State discipline.** Paths come from `paths.py`. Shared files are written via `store.py`
    (locked, fsync'd). Re-check state under the lock before acting. Every operation reachable
    from two contexts is idempotent.
13. **Testability seams.** Time, sleep, subprocess, tmux and transport go through `util`,
    `host.tmux`, and `transport` so the fakes can replace them. Only `paths`, `config`,
    `core.policy.caller` and `host.platform.setup_env` read `os.environ` for configuration.
    The mobile adapter's private runner owns bounded subprocess I/O and copies the environment
    only to identify its CLI children as app calls; it preserves caller identity hints.
14. **Moves safety.** Never two live copies; the source keeps everything until the destination
    verifies; nothing changes before preflight passes; never push, never force-move a ref, never
    delete work that differs from what was verified.
15. **Verbatim answers.** Decision answers are delivered byte-exact; nothing paraphrases,
    summarizes or invents an operator ruling.
16. **Untrusted inputs.** Repo `.airship/` executables run only in repos the operator trusted
    (`airship repo trust`). Repo move config is read from the base commit, never the working tree.
    Framework hooks never receive `AIRSHIP_UNIT`.
17. **Degrade, don't crash.** A missing or invalid framework behaves as `none` with a warning; an
    unparseable transcript or `.jsonl.zst` rollout degrades to screen observation; an
    unreachable host is a partial result.
18. **Files outside the home** are only those listed in §5, each recorded by `init` and removed by
    `uninstall`.
19. **Tests run with stdin closed** and assert on JSON and exit codes. Real-runtime and real-tmux
    tests use throwaway `AIRSHIP_HOME`s and sockets; they never touch the user's default tmux
    server except through the read-only listing test.
20. **Scrub.** No personal names, private hostnames, user home paths, company product details,
    or dated history in code, docs, fixtures, commit metadata or binary assets. `test_scrub.py`
    runs on every commit.

Provider configuration and model selection are described in [config.md §9](config.md#9-openai-compatible-providers). Credentials live outside unit directories and move bundles. `LaunchSpec.provider` carries nonsecret metadata; `LaunchPlan.secret_env` carries environment-name/provider-id references. The generated launcher invokes `_provider-exec` to resolve the host key immediately before executing the runtime.

Unit command metadata is cached under `state/commands/<digest>.json`, keyed by runtime and working
directory, for 30 seconds. `paths.command_cache(key)` owns that path. `unit-commands --refresh`
bypasses it. The app reads only this CLI surface; runtime configuration and skill files stay on the
unit’s host. Discovery never sends a user prompt or resumes a conversation.
