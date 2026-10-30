# Porting map

This guide maps each predecessor function, constant and app file to the airship module that replaces it, and says what must be generalized on the way. Use it while porting. The behaviour contracts live in the other spec docs, and where one of them disagrees with this map, that doc wins:

| Topic | Owning doc |
|---|---|
| Package layout, unit model, on-disk layout | `00-architecture.md` |
| Commands, envelope, exit codes, `error.code` strings, caller rules | `cli.md` |
| `config.json`, `host.json`, permission modes, model and context keys | `config.md` |
| Claude, Codex and stub adapters, ready gate, delivery, refresh | `runtimes.md` |
| Framework contract and the default framework | `frameworks.md` |
| Moves and evacuate | `moves.md` |
| tmux servers, adopt, decisions, tick, notifications | `tmux-and-decisions.md` |
| macOS app | `app.md` |
| Test layers and the E2E gate | `testing.md` |

## Native source ownership

The frozen Python package and suite have been removed. The historical function map below is retained for contract archaeology; its Python paths do not identify live files. Production ownership is:

| Surface | Native source |
|---|---|
| Command catalog, schemas, public envelopes | `crates/airship-protocol/` |
| Runtime adapters, configuration, storage, moves and host operations | `crates/airship-engine/` |
| CLI, service, private command routing and executable adapters | `crates/airship/` |
| Default framework and quickfix resources | `crates/airship-framework-default/` |
| Native acceptance runners, release tooling, scrub and boundary checks | `xtask/` |
| Compatibility schema baselines | `crates/airship/tests/fixtures/reference-schemas/` |
| Scrub rules and permitted contributor identity | `xtask/data/scrub/` |

Native suites assert the public contracts directly. They retain frozen schema baselines without executing a Python reference. The contained builtin boundary/recovery suite owns external-effect uncertainty and retry coverage. User Python projects and external Python framework entrypoints remain supported.

## 0. Conventions


- **Predecessor names.** The predecessor's own prefix is written `<p>` (lower case) or `<P>` (upper case). So `<p>-status` is a wrapper script, `<P>_REPO` an env var, `@<p>_orch` a tmux option and `<P>Store` a Swift type. The scrub test denies the real prefix, so the placeholder is what goes into the repo.
- **Verdicts:**
  - **port**: copy the logic and rename it.
  - **G**: generalize. The note names the host- or product-specific part to remove.
  - **fw**: moves into the default framework (`crates/airship-framework-default/data/default/`).
  - **cut**: dropped, for the reason given.
- **Code rules.**
  - The native Rust/service target is owned by `00-architecture.md` and `service.md`. The Python-shaped entries below describe the retired implementation.
  - Rust libraries return errors and never print or exit.
  - `crates/airship/` owns executable envelopes and exit codes.
  - The service writer commits state and events atomically in SQLite. Offline migration/repair takes the same exclusive lock.
- **Neutral examples.** Hosts are `box-a`, `box-b` and `studio`, the repo is `git@github.com:you/app.git`, the user is `you`, and models are written `<model>`.

## 1. Choices this map assumes

The designs fed into these specs disagreed on a few points. The positions below are the settled ones; `00-architecture.md` and `cli.md` are authoritative where this summary is shorter.

1. **Exit codes.** Codes 0 to 9 keep the global meanings. Moves add 10 to 13. Framework errors get their own code, 14.

   | Exit | kind | Exit | kind |
   |---|---|---|---|
   | 0 | ok | 8 | partial |
   | 1 | internal | 9 | ambiguous |
   | 2 | usage, and `confirmation_required` | 10 | rolled_back (move; the source resumed) |
   | 3 | no_capacity | 11 | frozen (move; the unit runs nowhere, work intact) |
   | 4 | not_found | 12 | release_pending (move; the unit runs on the destination) |
   | 5 | not_ready (retryable) | 13 | in_progress (`move wait` timeout, or another driver holds the lease) |
   | 6 | refused (policy, `operator_only`, preflight fail, `needs_unattended`) | 14 | framework: a broken framework (`framework_missing`, `framework_invalid`, `framework_incompatible`, `framework_hook_failed`, `framework_checks_failed`) |
   | 7 | unreachable | | |

2. **Permission modes** are per host: `ask` (the default), `auto` and `unattended`.
   - They are changed with `host set <id> --permissions MODE --confirm "<mode> <id>"`, and `--unattended on|off` is an alias. A missing phrase exits 2 `confirmation_required`.
   - Frameworks read `AIRSHIP_MODE` and never pass bypass flags themselves.
3. **Paths** under `$AIRSHIP_HOME`:

   | Path | Holds |
   |---|---|
   | `units/<unit>/` | `spec.json`, `launch.sh`, `exec.json`, `runner.json`, `result.json`, `handoff.md`, `prompts/`, `logs/`, and generated per-session settings and brief |
   | `state/<unit>.json` | unit state, written under a lock |
   | `worktrees/<repo>/<unit>` | every worktree airship creates |
   | `repos/<host>/<owner>/<repo>.git` | mirrors |
   | `repos.json` | the auto-learned repo index |
   | `moves/` | move records |
   | `history/` | closed sessions |
   | `decisions/` | the inbox |
   | `frameworks/` and `lib/frameworks/` | user frameworks and the extracted built-ins |
   | `logs/`, `jobs/` | logs and detached job output |
   | `audit.jsonl`, `events.jsonl` | the operator audit trail and the notification feed |
   | `install.json` | every file written outside the home (replaces the predecessor's ad hoc trust list) |

4. **The handoff is a fixed file**, `units/<unit>/handoff.md`. It replaces the predecessor's newest-`HANDOFF-*.md` glob. A handoff counts as fresh when its mtime is at or after the refresh request.
5. **Context default.** Claude refreshes at 70% of the model's window. Codex uses its native auto-compact point unless the user sets a limit. No fixed token default exists.
6. **The tick resumes interrupted moves** (`moves.auto_resume`, on by default), as `moves.md` specifies.
7. **One tmux session per unit** on the `-L airship` server. tmux options use these names:
   - core tags: `@airship_unit`, `@airship_role`, `@airship_runtime`, `@airship_sid`, `@airship_started`, `@airship_dir`, `@airship_origin`, `@airship_host`, `@airship_parent`, `@airship_perm`, `@airship_model`, `@airship_effort`, `@airship_weight`, `@airship_framework` (full table: `tmux-and-decisions.md` §2.3);
   - move tags: `@airship_move` (set while leased), `@airship_move_failed`, `@airship_moved_from`;
   - framework tags: `@airship_tag_<k>`.

## 2. Target package

`00-architecture.md` owns this tree; it is repeated here so the map can be read on its own.

```
airship/
  __init__.py __main__.py errors.py paths.py util.py store.py model.py context.py
  config.py        config.json / host.json load, validate, get/set, push
  inventory.py     hosts, targets, self id, host.json documents
  transport.py     local/ssh call, stream (JSONL), fanout, pipe, ping
  host/
    tmux.py        Server (airship socket, full API), ForeignServer (read-only), AdoptedPane
    server.py      `server ensure|rehost|status`; launchd / systemd / cli hosting
    procs.py       process table/tree/cwds/open files/ports/kill (macOS lsof, Linux /proc)
    platform.py    OS metrics, disk/mem, login shell, PATH, case sensitivity, python check
    scheduler.py   launchd / systemd --user / cron entries for `tick` and `tick --fast`
  runtimes/
    __init__.py    registry: get / names / detect
    base.py        Runtime protocol, RuntimeCaps, ToolCheck, ModelInfo, Blocked, SessionRef
    screen.py      pure screen parsing shared by adapters
    caps.py        per-CLI-version capability probes
    claude/        adapter.py dialogs.py roster.py session.py
    codex/         adapter.py dialogs.py roster.py session.py
    stub/          adapter.py tui.py   (tests, `tour`; `--emulate` = the harness's fake CLIs)
  repo/
    git.py identity.py checkout.py worktree.py   (shared by core and moves)
  core/
    state.py units.py history.py activity.py status.py placement.py
    policy.py      caller resolution, operator-only guard, audit.jsonl, forgery check, asker rules
    permissions.py modes, confirmation phrases, --apply planner, policy push, drift
    models.py      model / effort / ctx_limit resolution and validation
    decisions.py delivery.py hooks.py refresh.py tick.py notify.py
    others.py      `other` rows (unmanaged panes) and the capture budget
    adopt.py       in-place adopt, reparent, release
    oneshot.py     `airship exec` (headless agent step for runners)
  framework/
    model.py loader.py render.py roles.py tiers.py
    exec.py        JSON-in / JSON-out executable calls, state blobs, failure policy
  moves/
    api.py records.py checks.py facts.py workspace.py carry.py deps.py freeze.py
    hostops.py driver.py stream.py prompt.py evacuate.py gc.py
  install/         init.py doctor.py uninstall.py hosts.py skill.py tour.py
  cli/             main.py catalog.py envelope.py text.py guide.py
  data/            schemas/*.json guide.md.tmpl mechanics.md.tmpl frameworks/{default,none}/
```

## 3. Function map: the host script

### 3.1 Globals and constants

| Predecessor | Airship | Verdict and notes |
|---|---|---|
| `HOME`, home dir, `STATE`, `DECISIONS`, `LOG` | `paths.*` | port. The test override `<P>_DIR` becomes `AIRSHIP_HOME`. |
| `PATH` | `host/platform.base_path`, `setup_env` | G: a personal toolchain path becomes common prefixes plus `hosts.<id>.extra_path`. |
| `DEFAULT_CTX_LIMIT` | `core/models` (ctx derivation) | G: a personal fixed limit becomes window-derived (§1.5). |
| `LANES_SESSION` | — | cut: one session per unit. |
| `GH_REPO` | fw `bin/forge.py` (repo from the unit's remote) | G: a hardcoded product repo. |
| `TIERS`, `DEFAULT_TIER` | fw `tiers` (effort only) and `roles.<r>.tier`; `framework/tiers` | G: pinned model ids removed. Models come from config (`config.md`). |
| `HOST`, `ALIASES`, `SELF`, `load_env` files | `inventory`, `config` | G: per-host `.env` files become `config.json` `hosts{}` plus a pushed `host.json`. |
| `TMUX_SOCKET` | `host/tmux` (managed `-L airship` plus watched servers) | G: the per-host socket special case is removed. |
| `HISTORY`, `HISTORY_KEEP`, `PRUNE_GRACE` | `paths.history_dir`, config `history.keep` (60), `history.sweep(grace=60)` | port |
| `ID_RE` | `runtimes/*/session` | port |
| `SGR` | `runtimes/screen` | port |
| `ACTIVITY_CACHE` | `core/activity.Poll` cache (`state/activity.json`) | port |
| `SHELLS` | `host/platform.SHELLS` (plus the user's login shell) | port |
| `CODEX_ASK` | `runtimes/codex/dialogs.DIALOGS` | port, plus trust and login strings |
| `LOGIN_PROMPT` | `runtimes/<rt>/dialogs` (`login` kind) | port, split per runtime |
| `HANDOFF_ASK` | `core/refresh.BUILTIN_REQUEST`; fw `refresh.request` | G: skill name, file naming, the predecessor's own name |
| `TICK_IDLE`, `TICK_NUDGE_GAP`, `TICK_IDLE_LANES` | fw settings `tick.idle_minutes`, `nudge_gap_minutes`, `idle_minutes_with_lanes` | fw |
| `TICK_RESTART` | config `tick.restart_after_minutes` (core) | port |
| `STALL_AFTER` | fw setting `tick.stall_hours` | fw |
| `HEALTH_NUDGE`, `STALL_NUDGE` | fw `prompts/tick-idle.md`, `tick-stall.md` | G: tick prefix becomes `[airship-tick HH:MM <check>]`; wording neutral, no merge policy, no operator title |
| `THROUGHPUT` | fw status hook state blob | fw |
| `MOVES`, `PHASES` | `paths.moves_dir`; `moves/records` (13 driver steps) | G: 8 phases become preflight, reserve, quiesce, freeze, snapshot, transfer, prepare, fence, start, verify, go, release, finalize |
| `MOVE_ALLOW` | `moves/carry` (ignored files of 10 MB or less carried by default; `.airship/move.json` `carry[]`) | G: a product `tmp/` convention |
| `MOVE_SKIP` | `moves/carry.SKIP` | port and extend |
| `MOVE_MAX_MB`, `IDLE_WAIT`, `VERIFY_SECS` | config `moves.max_carry_mb`, `idle_wait_s`, `verify_s` | port |
| `MIN_CODEX` | `runtimes/codex` resume `min_version` | port |
| `E2E_LOCK` | — | cut: becomes a repo or framework `blockers[]` pidfile entry |
| `HOST_IDS`, `HOST_LABELS` | `inventory` | G: fixed host names |
| `COMMANDS`, `__main__` | `cli/catalog.COMMANDS`, `cli/main` | G: ten wrappers become one CLI |

### 3.2 Basics and screen parsing

| Predecessor | Airship | Notes |
|---|---|---|
| `log` | `util.log` | |
| `load_env` | — | cut (§3.1) |
| `run` | `util.run` | |
| `die` | raise `errors.AirshipError` | mapped to envelope plus exit code |
| `tmux` | `host/tmux.Server.run` | every call passes an explicit `-L` or `-S` |
| `ssh`, `on_host` | `transport.ssh_argv`, `transport.call` | ControlMaster `$AIRSHIP_HOME/run/cm-%C`, `AIRSHIP_FORWARDED=1`, remote `.airship/bin/airship` |
| `read_json`, `write_json` | `store.read_json`, `write_json` | atomic, with locked RMW in `update_json` |
| `last_line` | `runtimes/screen.last_line` | |
| `open_dialog` | `runtimes/screen.claude_dialog` → `claude/dialogs` | feeds `blocked()` |
| `pane_busy` | `runtimes/screen.busy_hint` inside `Runtime.idle_reason` | |
| `codex_last_message` | `runtimes/codex/session.screen_last_message` | |
| `undimmed`, `input_draft` | `runtimes/screen` | used by `Runtime.ready_for_input` |

### 3.3 Context and transcripts

| Predecessor | Airship | Notes |
|---|---|---|
| `project_key` | `runtimes/claude/session.project_key` | fixtures cover `/tmp` → `/private/tmp` and long paths |
| `newest_transcript` | `runtimes/claude/session` (fallback only) | the session id is set at launch with `--session-id` |
| `ctx_tokens` | `runtimes/claude/session.ctx_tokens` | |
| `codex_ctx_tokens` | `runtimes/codex/session.ctx_tokens` | `.zst` gives `None` |
| `is_rollout` | `runtimes/codex/session.is_rollout` | accepts `.jsonl` and `.jsonl.zst` |
| `orch_ctx_tokens` | `Runtime.observe().ctx_tokens` | core never branches on a runtime name |
| `last_assistant_text` | `runtimes/claude/session.last_assistant_text` | prefer the Stop payload's last assistant message |
| `newest_handoff` | — | cut: fixed `handoff_path` (§1.4) |

### 3.4 tmux inventory and unit state

| Predecessor | Airship | Notes |
|---|---|---|
| `WIN_FIELDS` | `host/tmux.PANE_FIELDS` | `@<p>_orch`, `@<p>_lane`, `@<p>_agent`, `@kind`, `@ref`, … become the §1.7 tags |
| `windows` | `host/tmux.Server.panes`, `ForeignServer.panes` | one `list-panes -a` per server per poll |
| `lane_windows` | `core/units.list_units(role="lane")` | |
| `orch_state`, `set_orch_state` | `core/state.get`, `update`, `mutate` | locking fixes the hook / tick / clear-watcher races |
| `ctx_limit` | unit state `ctx_limit`, resolved by `core/models` at start | `<P>_CTX_LIMIT` becomes `--ctx-limit` / config |
| `parse_tokens` | `util.parse_tokens` | adds `70%` and `0.7` |
| `codex_orch_rollout` | `runtimes/codex/session.session_id` | G: any Codex unit. Open rollout (lsof or `/proc`), non-subagent, `cwd` match; refuse when ambiguous, never pick the earliest |

### 3.5 History

| Predecessor | Airship | Notes |
|---|---|---|
| `history_records` | `core/history.records` | |
| `claude_session` | — | cut: the sid is known at launch (`@airship_sid`); adopt reads `~/.claude/sessions/<pid>.json` |
| `codex_session` | `runtimes/codex/session.find_session` | fallback only |
| `lane_tokens` | — | cut: it guessed from product issue numbers |
| `archive_window` | `core/history.archive` | G: per-kind branches become `Unit` fields plus `Runtime.session_id` |
| `close_window` | `core/history.close` | |
| `sweep` | `core/history.sweep` | G: the controller-host exemption is removed, every host sweeps, and a leased (moving) pane is never swept |
| `mem_free_pct` | `host/platform.mem_free_pct` | Linux (`MemAvailable`) added |

### 3.6 Activity and status

| Predecessor | Airship | Notes |
|---|---|---|
| `question_tail` | `runtimes/screen.question_tail` | |
| `iso_epoch` | `util.iso_epoch` | |
| `codex_turn` | `runtimes/codex/session.turn` | |
| `codex_pane_rollout` | `runtimes/codex/session.session_id` (cached in `Poll.cache`) | |
| `claude_question` | `runtimes/claude/adapter.observe` (size-keyed cache) | |
| `pane_activity`, nested `act` | `core/activity.unit_activity`, `pane_activity`, plus `Runtime.observe` and `Runtime.blocked` | runtime branches move into the adapters. A dialog gives `needs_you` with a `blocked{}` object |
| `load_activity_cache`, `save_activity_cache` | `core/activity.Poll.take`, `save` | |
| `cmd_activity` | — | cut: `status` covers local rows |
| `cmd_status` | `core/status.host_status`, `cmd_status`, `watch` | G: macOS data-volume path → `platform.disk_free_gb`; sysctl chip → `platform.metrics`; the orch/lane/other split → `units[]` plus `other[]`; throughput → `unit.framework` / `host.framework` chips; `--brief` kept for placement; `--watch` added for the app |

### 3.7 Lanes and placement

| Predecessor | Airship | Notes |
|---|---|---|
| `resolve_tier` | `core/models` plus `framework/tiers` plus `Runtime.roster` | G: "first model present in the cache wins" is gone. Model comes from flag > tier > config > runtime default. A model missing from the roster is used anyway and flagged `model_unverified` |
| `issue_labels` | fw `bin/roles.py` (`role.resolve`) via `bin/forge.py issue-get` | G: gh, a product label and repo become settings `labels.light` and the remote |
| `pr_branch` | fw `bin/roles.py` via `forge.py pr-get` | |
| `capacity` | `core/placement.capacity` | G: per-host caps files → `HostConfig` slots, heavy slots, memory floor, `accepts` |
| `fits` | `core/placement.fits` | port; counts unexpired move reservations |
| `place` | `core/placement.place` | G: fixed host order → scoring over inventory, `accepts`, tags and headroom; config order breaks ties |
| `find_worktree` | `repo/checkout.branch_holder`, plus `role.resolve` `affinity.worktree_branch` | G: resolve-lane host affinity becomes generic |
| `cmd_lane` | `framework/roles.cmd_lane` and `core/units.cmd_lane_run` | G: fixed role choices, host choices and the default parent name come from the framework, the inventory and the caller |
| `lane_spawn` | `framework/roles.compile_role` → `core/units.start` (runner as a command unit) → runner calls `airship exec` | G: product build/review/resolve scripts, a product worktree env var, the model env var, the review tree, `origin/main`, `zsh -l` and the spawn stagger become the role `cwd` strategy, the runner contract and `core/oneshot` (`airship exec`) under the host permission mode |
| `lane_ls` | `cli/text` renderer of `ls --role lane --host all` | |
| `refuse_if_moving` | `core/units.refuse_if_moving` | reads the move lease (exit 5 `unit_moving`) |
| `lane_stop` | `core/units.stop` | |
| `lane_reap` | `core/history.cmd_reap` (`--host all` via fanout) | |

### 3.8 Decisions and delivery

| Predecessor | Airship | Notes |
|---|---|---|
| `cmd_ask` | `core/decisions.ask` with `core/policy.asker_for` | G: operator title, GitHub hint, brief references. Adds `--as <label>`. A lane is refused even with `--as`. The open cap applies to `--as`. Limits 200/600/400 characters |
| `orch_target` | `core/units.find` | |
| `send_line` | `Runtime.send` → `host/tmux.Server.send_text` | adapter-specific submit timing |
| `answer_message` | `core/decisions.answer_message` | prefix becomes `[answer <id>] Q: … — A: …` |
| `open_decisions` | `core/decisions.open_` | |
| `accept_text` | `core/decisions.accept_text` | |
| `record_answer` | `core/decisions` (locked update, records `answered_by`) | |
| `orch_ready` | `core/delivery.ready` | adds `moving`, `refreshing`, `blocked` |
| `deliver_answers` | `core/delivery.deliver_answers` | verbatim; external askers are never typed into a pane |
| `cmd_answer` | `core/decisions.cmd_answer` | operator-only: `agent_safe:false`, refused from managed panes, external callers pass `--operator`, audited |
| `pending_answers` | `core/decisions.pending_answers` | |
| (new) | `core/policy.forbid_forgery` (`(?i)\[\s*answer\b`) on `send`, prompts, notes, `ask` fields, tick actions | anti-forgery |
| (new) | `core/decisions.park`, `unpark`, `install_parked` | `moving` status during moves |

### 3.9 Hooks, launch, refresh, tick

| Predecessor | Airship | Notes |
|---|---|---|
| `hook_out` | `Runtime.hook_response` | `hook` writes the runtime's native JSON and is exempt from the envelope |
| `cmd_hook` | `core/hooks.handle` → `core/refresh.on_session_start`, `on_stop` | G: `<P>_ORCH` → `AIRSHIP_UNIT`; `lane ls` text → the units summary with framework chips; global settings hooks → per-session `--settings` |
| `orch_dir` | `repo/worktree.prepare` | G: worktree dir/prefix env and `origin/main` → `worktrees/<repo>/<unit>` with base `@default` (`refs/remotes/<r>/HEAD`) |
| `orch_runtime` | unit state `runtime`; config `defaults.*_runtime` | `<P>_ORCH_RUNTIME` → `--runtime` |
| `codex_window` | `runtimes/codex/adapter.size_window` | port the math exactly; the tests compare against it |
| `codex_cmd` | `runtimes/codex/adapter.launch`, `resume` | G: bypass flag only in `unattended` (mode flags per §1.2); the tier env var → `core/models`; brief = mechanics plus framework sections as `developer_instructions` |
| `claude_cmd` | `runtimes/claude/adapter.launch`, `resume` | G: the hardcoded default model and effort are removed (no `--model` unless resolved); `--session-id`; per-session `--settings`; `--append-system-prompt-file`; explicit `--permission-mode` |
| `spawn_agent`, `start_agent` | `core/units.start` (role `agent`) | G: the `agent-` prefix and the default product checkout → `--cwd` or the caller's cwd |
| `agent_cmd` | `Runtime.launch`, `resume` | G: always-bypass → host permission mode |
| `resume_history` | `core/history.resume` | |
| `wait_idle` | `core/units.wait_until` | `wait --until idle|ready|exited|needs_you|answered` |
| `trust_folder` | `runtimes/claude/session.trust_folder` | each entry recorded in `install.json` so `uninstall` removes it |
| `cmd_orch` | split across catalog commands | `start`, `restart`, `refresh`, `stop`, `auto`, `history`, `close`, `rename`, `adopt`, `reap`, `tick`; `agent` → `start --role agent`; `sweep` → `reap` |
| `adopt_orch` | `core/adopt` | G: Claude-only, same-server, idle-required → Claude and Codex on any watched server; `--in-place` (default for agents) or `--reparent` (required for orchestrators); `release` undoes in-place |
| `restart_orch` | `core/units.restart` | resumes the same sid with the host's current permission flags |
| `gh_time` | fw `bin/forge.py` | |
| `ago` | `util.ago` | |
| `throughput` | fw `bin/status.py` (`status.collect`) | G: hardcoded repo |
| `lanes_running` | `core/placement` (inventory-wide) | G: fixed host names |
| `tick` | `core/tick.tick` (skip moving or refreshing units, restart exited ones, deliver answers and outbox, sweep, move GC) plus fw `ticks` checks | nudges become framework checks `idle`, `stall`, `lane-done`, `gate-due`. A separate `tick --fast` every 60 s delivers answers and the outbox, detects dialogs for hookless panes and applies `--apply idle` restarts |
| `clear_watch` | `core/refresh.clear_watch` (detached `_clear`) | G: a global `pgrep -f "gh pr merge"` → the framework `refresh.busy` probe scoped to the unit's own process tree; re-checks the move lease right before `/clear` |

### 3.10 Shared move helpers and processes

| Predecessor | Airship | Notes |
|---|---|---|
| `sha256_file`, `path_digest` | `util.sha256_file`; `moves/workspace` digest | digest becomes `sha256:<hex>:<mode>` or `link:<sha>` (mode added) |
| `git`, `git_out`, `git_z` | `repo/git` | export runs with `GIT_OPTIONAL_LOCKS=0` |
| `run_to` | `util.run_to` | |
| `safe_name`, `one_line` | `util` | |
| `proc_table`, `proc_tree`, `proc_cwds` | `host/procs` | Linux `/proc` paths added |
| `proc_runtime` | `runtimes.detect` | |
| `open_rollouts` | `runtimes/codex/session.open_rollouts` over `host/procs.open_files` | |
| `rollout_path` | `runtimes/codex/session.rollout_path` | includes `.zst` |
| `claude_pid_session` | `runtimes/claude/session.pid_session` | |
| `claude_transcript` | `runtimes/claude/session.transcript` | |
| `kill_pids`, `pid_alive` | `host/procs` | the freeze kill set excludes the driver's process group |
| `pane_start` | `host/tmux.Server.start_command` | |
| `tmux_unquote`, `shell_inner` | `host/tmux` | `shell_inner` accepts the user's login shell |
| `arg_value` | `host/procs.arg_value` | |
| `session_env` | `host/tmux.Server.environment` | |

### 3.11 Move: source side

| Predecessor | Airship | Notes |
|---|---|---|
| `idle_reason` | `Runtime.idle_reason`; command units are always idle (core) | |
| `quiesce_reason` | `moves/freeze` (hard waits vs. idle) | hard waits hold even with `--when now` |
| `source_blockers` | `moves/freeze` classification plus `moves/checks` | G: a product e2e lock, a product compose name pattern and a product gate command → generic checks, repo `.airship/move.json` `blockers[]`, framework `move.blockers` |
| `is_merging` | fw `refresh.busy_probe` and `move.blockers.process_argv` | plus core's `freeze.IRREVERSIBLE` table |
| `e2e_lock_pid` | — | cut: generic `pidfile` blocker |
| `compose_projects` | `moves/freeze` (compose `working_dir` label inside vs. outside the workspace) | owned containers are left running; never `down`, never volumes |
| `unit_window` | `core/units.find` | G: controller-host session-name match |
| `describe_unit` | the unit's recorded `spec` plus `Runtime.session_ref` | G: argv parsing and lane-kind runtime inference are replaced by the launch spec |
| `transcript_model` | `runtimes/claude/session.transcript_model` | |
| `codex_last_step` | `runtimes/codex/session.last_step` | |
| `observe` | `moves/facts.source_facts` (uses `core/activity.Poll`) | |
| `other_pane_roots` | `moves/workspace` classification (`git-shared` detection) | scans both servers |
| `workspace_shared` | `moves/workspace.classify` | G: a review-tree env var → `git-owned` / `git-sole` / `git-shared` / `dir` / `none` |
| `unit_summary` | `moves/facts.source_facts` | G: prefix and lane root → repo identity and mode |
| `source_check` | `moves/checks` (source checks) | |
| `move_export` | `moves/hostops` `_move export` (lease → quiesce → freeze → snapshot, one detached job) | |
| `freeze_unit` | `moves/freeze.freeze` | G: product checkout guard → workspace mode; "terminal" runtime → command units |
| `park_decisions` | `core/decisions.park` | |
| `snapshot_workspace`, nested `mine` | `moves/workspace.snapshot` plus `moves/carry` | G: base `origin/main` → have negotiation; separate staged and unstaged patches; index bits, sparse, LFS, submodules; `mine` (mtime rule) becomes `git-shared` mode |
| `snapshot` | `moves/workspace.snapshot` plus `moves/records` | G: `from_env.prefix/repo` → repo identity |
| `export_session` | `Runtime.export_session` | opaque bytes; Codex also carries sub-agent rollouts and the index line |
| `write_manifest`, `verify_bundle` | `moves/records` (manifest v1, written last), verified in `_move recv` | manifest sha passed by the driver |
| `move_release` | `moves/hostops` `_move release` | G: controller-host history special case. Re-hash before removal, write a backup ref, retain the bundle |
| `move_rollback` | `moves/hostops` `_move rollback` | G: host labels and wrapper wording. Needs a confirmed destination abort after the fence; resumes under the source's own policy |
| `move_phase` | `moves/records` (events.jsonl) | |
| `resume_prompt` | `moves/prompt.resume_prompt` | G: product name and host labels. Paths only when they differ |
| `resume_cmd` | `units.start(ctx, spec, resume=sid, prompt=None)` on the destination | G: source permission flags were copied; the destination's policy now wins |
| `map_path` | `moves/prompt.map_path` | workspace root first, then home |

### 3.12 Move: destination side

| Predecessor | Airship | Notes |
|---|---|---|
| `dest_facts` | `moves/facts.dest_facts` | G: lane-only counts → `placement.capacity` with reservations |
| `dest_refusals` | `moves/checks` (dest checks) | G: "orchestrators only on certain hosts" → `accepts`; "no product checkout" → repo resolution or mirror; unconditional gh login → framework `requires.commands`; one-line refusals → pass/info/warn/wait/fail plus remedy |
| `version_tuple` | `util.version_tuple` | |
| `logins` | `moves/facts` cached tool facts (`Runtime.check`, 10 min) | |
| `dest_check` | `moves/hostops` `_move check-dest` | returns `have` tips |
| `dest_root` | `moves/workspace.land` | G: worktree dir/prefix/lane root → `worktrees/<repo>/<unit>` |
| `branch_holder` | `repo/checkout.branch_holder` | |
| `workspace_matches` | `moves/workspace.verify` | content, mode, HEAD and `write-tree` |
| `rehydrate_workspace` | `repo/checkout.resolve` plus `moves/workspace.land` | G: product checkout → identity → config, index, same path, mirror, new mirror or full bundle; main/master guard → detected default branch; never reset |
| `import_session` | `Runtime.import_session` | Claude transcript goes into the destination cwd's slug dir |
| `install_deps`, nested `go` | `moves/deps` (DETECTORS, mirror rule) | G: uv and pnpm only → lockfile table plus repo `.airship/rehydrate` or framework `move.rehydrate`; never fatal |
| `move_import`, nested `phase` | `moves/hostops` `_move prepare` and `_move commit` | |
| `open_and_resume` | `moves/hostops` `_move commit` → `units.start` | G: shared lanes session, `agent-` prefix, controller-host sessions → one session per unit; idle resume with no prompt |
| `verify_resume` | `Runtime.verify_resumed` plus `blocking_screens` | G: product trust wording |
| `status_lists` | `core/status` | |
| `move_abort` | `moves/hostops` `_move abort` | G: product checkout → recorded `created[]`; salvage rule |
| `list_units` | `moves/hostops` `_move units` | G: controller-host runtime rule |
| `cmd_move` | `cli/catalog` `_move *` → `moves/hostops` | adds `reserve`, `send`, `recv`, `fence`, `finalize`, `cancel`, `gc` |
| `move_path`, `read_move`, `write_move`, `set_phase`, `new_move_id` | `moves/records` | separate src/dst records with CAS transitions, fsync'd writes, a per-move flock |
| `move_fields` | `moves/records.unit_move_fields` | status `move{}` |

### 3.13 Driver, evacuate, attach, usage

| Predecessor | Airship | Notes |
|---|---|---|
| `parse_host` | `inventory.get` | G: hard-coded aliases |
| `Driver.__init__`, `save`, `mark` | `moves/driver` (the drive cache is rebuildable from the records) | |
| `Driver.call`, `Driver.stream` | `moves/driver` over `transport.call` / `stream`, with transport classification | `unknown` never rolls back by itself |
| `Driver.copy` | `moves/stream` `_move send` piped into `_move recv` | G: rsync through the controller → a stdlib tar stream |
| `Driver.check` | `moves/checks` report (`move check`) | |
| `Driver.src_ws_hint` | `moves/checks` workspace remedies | |
| `Driver.run`, nested `on_line` | `moves/driver.run` (stateless loop over the resume table) | always detached; the foreground follows events |
| `Driver.fail` | `moves/driver` outcome mapping | exits 10, 11, 12, 13 |
| `host_capacity` | `core/placement.capacity` | |
| `plan_evacuation` | `core/placement.plan_evacuation` (pure) | G: fixed host order → placement; reserves as it plans |
| `cmd_<p>`, nested `one`, `go`, `say` | `moves/driver.cmd_move`, `cmd_move_check`; `moves/evacuate.cmd_evacuate` | G: fixed host fanout with the controller excluded → inventory with `evacuate_target` |
| `cmd_attach` | `core/units.cmd_attach` plus `host/tmux.Server.attach_argv` | G: the default product orchestrator target is removed; remote uses `ssh -t … airship attach`; `other` rows are attachable |
| `claude_usage` | — | cut: private endpoint and OAuth token |
| `codex_usage`, `cmd_usage` | — | cut: deferred |

## 4. Other predecessor sources

| Predecessor | Airship | Notes |
|---|---|---|
| hook installer: hooks in the global `~/.claude/settings.json` | `runtimes/claude/session.settings_for` (per-session `--settings`) | never edits global settings |
| hook installer: the bypass-dialog suppression key | per-session settings in `unattended` mode only | verify manually (`testing.md`) |
| hook installer: crontab line | `host/scheduler` via `init` | two entries: `tick --fast` and `tick` |
| deploy script | `install/hosts.deploy`, `install.sh`, `skill install` (frozen legacy reference) | Legacy zipapp/absolute-Python wrapper deployment is removed in Wave 5; native deployment uses checksummed platform artifacts and authenticated service routing per `00-architecture.md`. |
| ten `bin/` wrappers | one `~/.airship/bin/airship` sh wrapper | see the table below |
| per-host caps env files | `config.json` `hosts{}` plus `host.json` | |
| orchestrator brief: mechanics (lanes, tiers, asking, context) | `data/mechanics.md.tmpl`, generated from inventory, roles and tiers | |
| orchestrator brief: judgment and ASSUMED, gates and trains, loop hygiene | fw `brief/50-judgment.md`, `20-pipeline.md`, `80-loop.md` | neutral; cadences become settings |
| orchestrator brief: speed policy, area ownership, machine list | — | cut: personal policy |
| cross-host skill | `guide --format skill` → `integrations/claude-plugin/skills/airship/SKILL.md` (generated) | |
| move tests | `tests/unit/test_moves_*.py` plus the crash-matrix simulator | neutral fixtures, FakeTransport |
| activity tests | `tests/unit/test_runtimes_{claude,codex}.py` plus `tests/fixtures/screens/<rt>/<ver>/` | |
| protocol doc | `docs/protocol.md` v1 | rewritten; no version stamps tied to dates |

Wrapper mapping:

| Predecessor wrapper | Airship command |
|---|---|
| `<p>-status` | `status` |
| `lane` | `lane` |
| `<p>-ask`, `<p>-answer` | `ask`, `answer` |
| `<p>-orch` | `start`, `restart`, `refresh`, `stop`, `auto`, `history`, `close`, `rename`, `adopt`, `reap`, `tick` |
| `<p>-hook` | `hook <runtime> <event>` |
| `<p>-attach` | `attach` |
| `<p>-move` | `_move …` |
| `<p>` (laptop driver) | `move`, `evacuate` |
| `<p>-usage` | cut |

## 5. Generalization rules

Each row turns a predecessor assumption into a mechanism that works on any setup. Apply them to every function, including ones these tables missed.

| Predecessor assumption | Airship mechanism | Owner |
|---|---|---|
| A fixed set of named hosts, labels and aliases | inventory (`host add/ls/rm`), `host.json`, `--host auto` placement | `config.md` |
| One product repo per host, at a known path | repo identity (root commits plus normalized remote), `repos.json`, config `repos`, auto mirror | `moves.md` |
| `origin/main` as the base and default branch | `refs/remotes/<r>/HEAD`; "have" negotiation for bundles | `moves.md` |
| Product-specific blockers (lock files, compose names, gate command, merge) | generic freeze classes, `IRREVERSIBLE`, repo/framework `blockers[]`, `busy_probe` | `moves.md`, `frameworks.md` |
| uv and pnpm installs | `moves/deps.DETECTORS` mirror rule plus `.airship/rehydrate` | `moves.md` |
| `zsh -l` | `$SHELL -l -c` (`platform.shell_command`) | — |
| A personal toolchain PATH | `platform.base_path` plus `extra_path` | — |
| Pinned model ids and effort defaults | config `models.*` and `context.*`; tiers carry effort only; no `--model` unless resolved | `config.md`, `runtimes.md` |
| Fixed context limit | window-derived (§1.5) | `config.md` |
| Always-bypass permissions | per-host `ask` / `auto` / `unattended`, explicit flags every launch, destination wins on move | `config.md` |
| gh everywhere | fw `bin/forge.py` only; `requires.commands` | `frameworks.md` |
| Fixed roles (build/review/resolve) in core | framework `roles`; core reads `Caps` only | `frameworks.md` |
| Operator title in prompts | "operator" | — |
| The user's default tmux server for units | `-L airship` for units; default server watched read-only (`other` rows, adopt) | `tmux-and-decisions.md` |
| Controller-host special cases (socket, sweep exemption, sessions) | none; every host is identical | — |
| Wrapper scripts per command | one catalog-driven CLI | `cli.md` |
| Hand-edited state reads and writes | `store.update_json` under a lock | `00-architecture.md` |

The boundary lint (`testing.md`) fails if role names, tier names, `gh`, `ASSUMED` or `BLOCKED` appear as identifiers or string literals in `core/`, `runtimes/` or `moves/`.

## 6. App: Swift file map

Target: `app/Sources/Airship/`. The app is a thin client. `app.md` §19 is authoritative for the new file names; this table adds the predecessor's key types.
- Every data path runs the local `airship … --json`. The status feed is one long-lived `airship status --host all --watch --interval 5 --json` process that reads JSONL.
- The app calls `tmux` only in `--tmux-server` mode, the launchd helper.
- The terminal runs `airship attach <host:unit>`.

| Predecessor file (key types) | Verdict | Airship file and changes |
|---|---|---|
| `Activity.swift` (`Activity`, `ActivityInfo`, `StatusGlyph`, `Spinner`, `StatusLegend`) | keep | Map the `activity` enum, including `moving`, `starting` and `needs_you`. Drop the fallbacks for older host scripts. |
| `CommandPalette.swift` (`PaletteCommand`, `Palette`, `CommandPaletteView`) | keep, rework | Role entries and numeric-ref shortcuts come from `framework describe --json` (`ref.type`, `pattern`). Add Adopt for `other` rows and a Permissions entry per host. Destructive entries still need ⏎ twice. |
| `DecisionsView.swift` (`DecisionsSection`, `DecisionCard`, `OptionButton`, `FlowLayout`) | keep | Answers run `airship answer <id> --text … --operator` or `--accept --operator`. Show the asker (unit or `--as` label). A `moving` decision is greyed, and a typed answer is queued and retried after the move. |
| `<P>App.swift` (`Launcher`, `<P>App`, `AppDelegate`, `RootView`, `FullScreenEnabler`, `SidebarWidth`, `SidebarResizeHandle`, `LoginItem`) | keep → `AirshipApp.swift` | Rename. LoginItem becomes an opt-in setting. Add a first-run empty state for "airship CLI not found / no hosts" with `install.sh` and `init` guidance. |
| `LocalSessions.swift` (`LocalSession`, `AgentRuntime`, `LocalError`, `Local`) | cut | Local sessions are ordinary units on the local host, and history lives in the CLI. Fold `AgentRuntime` into the create form. |
| `Model.swift` (`HostStatus`, `Throughput`, `Orchestrator`, `Lane`, `MoveInfo`, `Decision`, `OtherWindow`, `HistoryEntry`, `PR`, `HostConfig`) | rewrite | A Decodable mirror of the `airship/v1` envelope: `hosts[]` with `units[]`, `other[]`, `decisions[]`, `history[]`, `moves[]`, `permissions`, `tmux`, `framework`. Every field is optional. `Orchestrator`/`Lane` become `Unit` keyed by `role`; `PR`/`Throughput` become generic `Chip`. The hosts constant becomes `host ls --json`. |
| `Moves.swift` (`<P>Host`, `MoveSource`, `DropCheck`, `PendingMove`, `MoveBadge`, `MoveSheet`, `EvacuateBanner`, `PowerWatch`) | keep UI, rewrite plumbing | Delete the `<P>Host` id/alias map. Drag runs `move check <h:u> --to all --json` and shows a chip per host section. MoveSheet renders the report (fails with remedy and Copy fix, waits, warnings, leave checkboxes, a permissions row with "Change … permissions…"). Moves run `airship move … --detach --json`. Persistent states are `rolled_back`, `frozen` (with "Bring back on …") and `release_pending`. `PowerWatch` becomes the evacuate offer, which only ever offers. |
| `NewLaneView.swift` (`NewLaneForm`, `CompactMenu`, `NewOrchForm`, `NewAgentForm`) | rewrite → `NewUnitView.swift` | One create form driven by `framework describe --json`, `models ls --json` and `models defaults --json`. A summary chip "<model> · high · 700K" opens the model/effort/context popover. The host picker shows each host's permission badge. Keep ⏎ to start, esc to cancel, focus in the name, narrow wrapping. |
| `Notifier.swift` (`Notifier`) | keep | Fed by `events[]` in each host frame (levels and keys from the host event; `app.md` §14). Must-notify cases: blocked dialog, frozen move. Falls back to `osascript`. |
| `Palette.swift` (`P`) | rewrite | New palette; the old values belong to another product. |
| `PanelView.swift` (`PanelView`, `HostSection`, `LocalSection`, `LocalSessionRow`, `HistoryBlock`, `HistoryRow`, `MemMeter`, `HoverRow`, `StopButton`, `Dot`, `OrchestratorRow`, `LaneRow`, `PRChip`, …) | keep layout, rewrite bindings | Host sections list units grouped by role. Every host header shows its permission badge (Asks first / Auto-review / amber Full Access), which opens `PermissionsSheet`. A collapsed "Other panes · N" group per host. Needs-you rows expand to dialog options. `PRChip` → generic `ChipView` from `framework` chips. Drop `LocalSection`. Keep `MemMeter`. |
| `PreviewWindow.swift` (`PreviewWindow`) | keep | `<P>_MOCK/PREVIEW/APPEARANCE/SNAPSHOT` → `AIRSHIP_*`. Fixtures are synthetic. |
| `Shell.swift` (`ShellResult`, `Shell`) | rewrite → `CLI.swift` + `Feed.swift` | `CLI.run(_ args:, host:, timeout:) async -> Envelope`, `CLI.spawnDetached(args, log:)`, and `Feed` for the one `status --watch` process. Remove the app's ssh ControlMaster code; the CLI owns ssh. |
| `Shortcuts.swift` (`SessionRef`, `NewForm`, `KeyRouter`, `Shortcuts`, `KeyCap(s)`, `SessionSlot`, `NewTypeBar`, `RenameField`, `ShortcutsSheet`, `OverlayHost`, `<P>Commands`) | keep | Rename types. Session order comes from units. Rename always runs `airship rename`; drop the label-only fallback. |
| `Store.swift` (`HostState`, `Health`, `<P>Store`, `Fmt`) | rewrite → `Store.swift` (`AirshipStore`) | State from `Feed`, actions from `CLI.run`. Remove terminal-app launchers, the dev-repo opener, `gh pr list` polling, the usage loop and the labels map. Keep the health and badge logic. |
| `TerminalPane.swift` (`TermTarget`, `TerminalPane`, `IconButton`, `<P>Terminal`, `<P>GhosttyView`) | keep | Ghostty is unchanged. The command is `airship attach <host:unit>`. Remove the reference to a third-party dictation tool. |
| `TmuxHost.swift` (`TmuxHost`) | keep, generalize | The LaunchAgent `<AIRSHIP_BUNDLE_ID>.tmux` runs `Airship --tmux-server`, which runs `tmux -L airship -D` as a child. On first run it calls `airship server rehost app`. Logs go to `~/Library/Logs/Airship/`. Fix the spin when tmux is missing by showing a "tmux not found" state. |
| `Usage.swift` (`HostUsage`, `ClaudeUsage`, `CodexUsage`, `UsageFmt`, `UsageButton`, `UsagePopover`) | cut | |
| `Tests/<P>Tests/TerminalClipboardTests.swift` | keep (GUI-only leg) | Add pure tests: palette scoring, check-report decoding, `Decision.isRecommended`, decoding with missing fields, MoveSheet argv builder. |
| `Package.swift`, `build.sh` | keep / rewrite | Product `Airship`. `build.sh` signs with `AIRSHIP_SIGN_ID`, uses `AIRSHIP_BUNDLE_ID` and still bundles the Ghostty resources. |
| `Icon/`, `Resources/*.icns`, `Fixtures/*.json` | cut | New mark. Fixtures are regenerated by the E2E harness. |
| app `AGENTS.md`, `CLAUDE.md` | rewrite | |

New files:

| File | Purpose |
|---|---|
| `PermissionsSheet.swift` | three mode cards, an affected-units list with an apply choice, typed host-id confirmation for Full Access, a 30 s Undo toast and a 24 h Undo |
| `ModelPickers.swift` | Settings → Models (Claude and Codex columns × orchestrator, lane and agent; "All hosts" or "This host only"), plus the per-unit "Model & context…" popover |
| `OtherPanes.swift` | `other` rows: Attach, Adopt, Adopt as orchestrator…, Move to… |
| `NewUnitView.swift` | replaces `NewLaneView.swift` |
| `Feed.swift`, `CLI.swift` | the status feed process and one-shot CLI calls (replace `Shell.swift`) |
| `CheckList.swift`, `Onboarding.swift`, `SettingsView.swift` | shared checks renderer, first-run states and Add host sheet, Settings window (`app.md` §10, §4, §15) |

## 7. Port order

1. **Contract.** `errors`, `paths`, `util`, `store`, `model`, `context`, `runtimes/base`, `framework/model`, the full `cli/catalog`, `cli/envelope`, `cli/main` dispatch, schemas, `tests/fakes`, the contract test and the scrub test. Every other module exists as a signature stub that raises `NotImplementedError`.
2. **In parallel**, each group owning its files exclusively:
   - `host/*`;
   - `runtimes/*` with screen fixtures;
   - `core/{state,units,history,activity,status,placement,others,adopt}`;
   - `core/{policy,permissions,models,decisions,delivery,hooks,refresh,tick,notify}` and `core/oneshot`;
   - `repo/*`;
   - `config`, `inventory`, `transport`, `install/*`;
   - `cli/{text,guide}`, `framework/*` and the default and `none` frameworks;
   - `app/`.
3. **Moves**, in the delivery order of `moves.md` §25: records and crash matrix, repo/workspace/carry, checks/facts, hostops/driver/stream, lease checks in core, adapter spikes, deps, evacuate, app.
4. **Integration.** The E2E gate in `testing.md`, run under the `default` and `none` frameworks, a custom framework, and with `frameworks/default` deleted.

**Port, don't rewrite**, for anything marked port: the screen parsers, `codex_window` math, `proc_*`, the decision and relay code, the refresh state machine, the move export/import cores and the resume prompt sentences. Changing behaviour there means changing a test first.

## 8. Legacy package layout and public interfaces

The frozen Python reference keeps the module interfaces below until its removal in Wave 5. `tests/test_contract.py` checks them against that reference. They are not native interfaces; `service.md` and `00-architecture.md` §7 own the native boundaries.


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

