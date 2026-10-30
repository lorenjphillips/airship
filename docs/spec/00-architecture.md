# 00 — Architecture

This document and [cli.md](cli.md) are the cross-cutting authorities. [service.md](service.md)
owns private IPC, identity, storage, lifecycle, event/replay, operation and migration details.
Domain specifications retain command behavior, runtime/session contracts, framework API 1,
move guarantees and client compatibility. [protocol.md](../protocol.md) is the public wire contract.

## 1. What airship is

A self-hosted control plane for managed agent units on user-owned hosts. One native `airship`
executable provides CLI, foreground host service, SSH bridge, built-in framework and later terminal
supervisor modes. There is no default TCP listener, relay, account or cloud requirement.
Swift clients remain native thin clients. Every command supports its existing JSON contract and
never prompts; `attach` is the only interactive command.

The Cargo workspace uses Rust 1.99.1, edition 2024. The legacy Python package `airship/`, its
zipapp and tests are a frozen temporary reference for isolated parity checks, removed in Wave 5.
No new production features or permanent fallback belong there. The native target requires no
Python for supported use, build, tests, installation, framework examples or release tools.
User projects and external framework executables may use Python or any other language.
The historical porting map and Python-specific client build instructions describe the legacy
reference pending their owning tooling/client waves; they cannot override this architecture.

Names remain: brand and executable `airship`, distribution `agentairship`, home `~/.airship`
(`AIRSHIP_HOME`), prefix `AIRSHIP_`, tmux socket `-L airship`, pane options `@airship_*`, public
schema `airship/v1`. Internal service, supervisor, framework and move versions are independent.

## 2. Components

```text
Swift clients / scripts / managed CLI
                  |
             native CLI
                  |
          private Unix socket
                  |
       host service ---- SSH stdio / authenticated service channel ---- peer service
          |      |             |
       SQLite  observers  independent tmux server
          |                    |
       events               managed units
```

The service owns mutable host state, authorization, durable operations, scheduling and
publication. CLI/app clients do not open writable storage or directly run host mutations.
The only offline writers are migration/repair under the same exclusive ownership lock.
Terminal ownership remains tmux until the native supervisor gate passes; existing/adopted
sessions remain usable without silent relaunch. The optional authenticated mobile adapter is
explicitly started and uses the same authorized operations; it creates no default listener.

## 3. Process model

### 3.1 CLI invocation

Catalog parsing produces a typed invocation; the service repeats validation and authenticates
the real peer before authorization. Local calls use private IPC; remote calls use the verified
origin service's SSH bridge. Fan-out keeps existing partial-result semantics. Help, version,
command/schema discovery and offline diagnostics work without a service. Ordinary reads never
install services or start agents. Unavailable service returns a registered error and recovery hint.

### 3.2 Runtime hooks

Hooks call the stable native executable and service; launch/session identity gates every
observation. Native lifecycle output remains outside the public envelope, exit 0 and inert on
service outage. Hook replies commit delivery intent before stdout and retain unknown outcomes;
StatusLine independently chains the user command unchanged. See service.md §§3, 7.

### 3.3 Tick

The service schedules bounded observation, reconciliation, queued delivery, restart and framework
checks. `tick` and `tick --fast` remain catalog commands requesting those passes; no periodic CLI
scheduler is installed. Configured tick periods remain scheduling policy. Moving/refreshing units
retain the same suppression rules. State changes are service transactions, never client read effects.

### 3.4 Jobs and process ownership

Long operations are durable service jobs. Persist intent and launch ID before external spawn;
reconcile uncertain spawn by launch ID plus verified process identity, never blind respawn.
Independent tmux owns units; they are never service children. Service-manager stop/restart/upgrade
must preserve tmux, process/session IDs and queues (launchd AbandonProcessGroup=true, systemd
KillMode=process). The atomic tmux birth stamp, deterministic name uniqueness and client-process
death proof in service.md §5 govern launch recovery; timeout alone cannot authorize a fresh ID. Native supervisors later have independent
lifetime too. Short helper deadlines and cancellation apply only to verified owned trees.

### 3.5 tmux server

Preserve explicit socket selection, foreign-server read-only behavior, adoption and app-hosted
privacy attribution. Existing managed-server login probes/sign-in use that server's bootstrap
context, never a fallback shell when managed-context inspection fails. Service adoption must not
change credential-store access or silently rehost/restart authenticated runtimes.

### 3.6 Concurrency

Service takes the canonical-home lifetime owner lock; SQLite serializes state/event transitions.
Unit input claims, entity revisions, move epochs and operation keys fence competing work.
No database transaction or unit claim is held across a framework-hook wait. Blocking work runs on
bounded execution contexts. See service.md §§5–7 for transaction and cancellation boundaries.

### 3.7 Optional mobile bridge

`mobile serve --operator --https-origin URL` remains explicit, foreground and controller-only,
on IPv4 loopback behind the configured HTTPS proxy, with existing token/header/origin bounds.
A token authenticates mobile requests, not local managed agents. Managed/unverified callers may
not start it. No automatic service installation or input retry; transport loss can be unknown.

## 4. Transport and hosts

Controller config/inventory ownership, worker overlays, host resolution and SSH configuration
ownership stay unchanged. Services use existing BatchMode aliases/ControlMaster routing and a
TLS 1.3 mutually authenticated channel inside SSH stdio, with per-host anchors enrolled through
authorized deployment. No private protocol trusts environment caller JSON. A raw SSH privileged
CLI call has unverified provenance; use origin service delegation. Mixed-version reads require
explicit tested support; incompatible moves/mutations refuse before effects.

Remote results remain ok, refused, failed or unknown. Broken pipes/deadlines do not prove failure;
inspect the accepted operation rather than repeat uncertain input. Move bundles travel through
the controller; bulk and terminal streams cannot starve control traffic. Apps continue using
public CLI envelopes and full-host status JSONL. No internal cursor replaces public JSONL.

## 5. State layout under `AIRSHIP_HOME`

Paths are made only by engine `paths`; home/run directories are owner-only. SQLite is the
mutable state authority; files remain for editable config, framework definitions, launch artifacts,
workspaces, attachments, move bundles and native transcripts. Pane tags are recoverable indexes.

```text
AIRSHIP_HOME/
  config.json  host.json          editable configuration and host inventory
  engine.json                    selected engine, schema/home epoch and DB generation
  run/owner.lock                 stable exclusive service/import/repair lock
  run/service.sock               local authenticated-process RPC
  run/bridge.sock                TLS-only SSH byte-relay endpoint
  state/control.sqlite3          relational state, operations, audit and committed event log
  identity/                      private per-host service certificate/key and enrolled anchors
  migration/                     manifest, verified backup and restartable import journal
  bin/airship                    native executable entrypoint
  lib/frameworks/  frameworks/    built-in and user framework definitions
  units/                         launch files, briefs, handoffs and runner-owned files
  uploads/  moves/  worktrees/    content files, bundles and owned workspaces
  logs/                          bounded redacted diagnostic logs
```

Legacy mutable JSON locations are importer inputs, not parallel authorities or mandatory live
exports. Installation ownership is stored transactionally; `install.json` is a compatibility
manifest for import/export and tracked filesystem effects. Durable filesystem writes use temp,
file fsync, rename, directory fsync before a committed DB reference. No state/event transaction
pretends to atomically include Git, terminal input or filesystem effects. See service.md §§6–8.

## 6. Unit and capability model

### 6.1 Unit
A unit is one managed tmux session on the `airship` server (or one adopted pane on a watched
server), plus a SQLite unit/launch record and `units/<unit>/` artifacts.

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
Core policy reads capability flags; role names are framework metadata, never working-method policy in engine modules.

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
Derived in the engine observation projection from: exit line or dead pane → `stopped|done|failed`; refresh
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

## 7. Workspace and module boundaries

The root workspace has four production crates: `crates/airship-protocol` (wire records,
errors, schemas and one catalog); `crates/airship-engine` (policy-free host/domain operations,
identity, storage, transport, adapters, moves and framework loader); `crates/airship` (executable
composition, CLI rendering, service and bridge modes); and `crates/airship-framework-default`
(built-in working method). `xtask/` owns development tooling and fixtures.

Protocol has no I/O; engine depends on protocol and never the default framework. Executable
composition dispatches built-in framework modes. Framework-default may use protocol but never
engine internals. Development crate is not a production dependency. Engine module graph,
concrete first-slice interfaces and exact dependency/features are owned by service.md §§1–2, 9.
Libraries return errors and values; only executable adapters render envelopes or exit. No
concrete runtime branching outside adapters; no framework roles/tiers or working-method policy
in units, runtime, moves or repository modules. Mechanical boundary checks enforce these rules.

## 8. Cross-cutting contracts

### 8.1 Envelope

Public schema stays `airship/v1`; `cli.md` owns all fields/errors/exits. Hook, attach, raw schema,
test TUI and `_move send` retain documented native/raw exceptions; `_move recv` returns an envelope.
No library prints envelopes. Internal request IDs/cursors are translated at the executable boundary.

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

The service verifies kernel peer UID/PID, native process start identity, managed/adopted ancestry
and launch generation. Environment hints and request JSON cannot grant authority. Missing/incomplete
proof is unverified and fails closed for privileged actions; `whoami` exposes additive `verified`.
Revalidate each mutation and retain restrictions on stale connections. Remote restrictions are
bound to an authenticated service channel and can only become stricter at destination.
Parent is the verified initiating unit, never service/helper/framework output. See service.md §§3–4.
This is an application permission boundary, not a sandbox against arbitrary same-account code
that reads keys/state, passes descriptors, controls tmux or deliberately erases process provenance.

### 8.4 Status
`status` is the single read model for every client. Hosts carry `metrics`, `capacity`,
`permissions`, `tmux`, `units[]`, `other[]`, `decisions[]`, `history[]`, `moves[]`, `events[]`,
`framework{}`, `usage{}` (shapes in `cli.md` §9.2). Every field is
optional for consumers; `docs/protocol.md` documents the shapes and `app/…/Model.swift` decodes
them tolerantly.

---

## 9. Contract and verification

Freeze observable public behavior with language-neutral successful/failing scenarios, typed
records and schema compatibility; Python signatures are not Rust interfaces. Generate help,
commands, guide and docs from one protocol catalog and schemas from the same typed records.
Keep the legacy tree/tests frozen until replacement coverage permits removal in Wave 5.
Native execution requires the test runner protections in testing.md before the first integration
case. No baseline or cross-compilation result counts as native platform/recovery evidence.

## 10. Rules for contributors

Use [AGENTS.md](../../AGENTS.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Pin toolchain and
Cargo.lock, keep dependencies minimal, enforce layers, no first-party unsafe, production
unwrap/expect/panic stubs, broad lint suppressions or added source/doc comments. Keep decisions
in owning specs. Preserve legal notices and original implementation discipline.

Never prompt except attach. Default permissions are ask; no looser fallback. Runtime flags
come from adapters and destination policy. All mutable state writes go through service
transactions or exclusive offline maintenance; all external effects have durable intent,
reconciliation and unknown-outcome rules. Keep secrets out of argv/logs/events/errors.
Preserve source work and unique commits until verified move release. Tests never touch real
runtime homes, sockets, installed apps or user service domains. Keep scrub, public contributor
identity, installer/release links and tracked outside-home ownership protections intact.
