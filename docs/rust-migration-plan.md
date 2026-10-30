# Airship Rust migration and swarm execution plan

Replace the Python implementation with an original Rust implementation, introduce a persistent service on each host, and preserve the native Swift clients. Deliver responsive updates, bounded resource use, recoverable operations, and installation without Python. Success means complete behavior coverage and measured improvements, not merely a compiling rewrite.

This is an implementation handoff. Gate 0 updates the authoritative specifications before implementation changes their rules. The existing isolation, permission, privacy, and release restrictions remain binding throughout.

## Scope and decisions

- Rust owns the CLI, host service, runtime adapters, moves, built-in framework executables, installer logic, test harness, fixtures generation, scrub checks, and release tooling. Replace the Python checks under `app/` and `ios/` with Rust tooling or native Swift tests.
- Keep SwiftUI, the existing design system, and the native terminal renderer. Rust does not replace the Mac or iOS UI. Keep necessary shell entry points and platform packaging metadata small.
- Ship one native `airship` executable per supported platform. Service, SSH bridge, built-in framework, and terminal supervisor entry points are modes of that executable, not separately versioned products.
- Introduce one service per user and Airship home on each host. It owns mutable host state, operation scheduling, runtime observation, and event publication. The CLI and apps remain clients.
- Use a local Unix socket and existing SSH routing. No default TCP listener, relay, account, cloud dependency, or distributed database. Preserve the optional authenticated mobile bridge as a separate transport over the same operations.
- Use local SQLite for mutable state and a transactional event log. Keep editable configuration, framework definitions, workspaces, attachments, and native runtime transcripts as files. Do not mirror entire native transcripts into SQLite.
- Introduce native Rust terminal supervisors after service parity. Keep tmux during migration and retain its adapter for existing and adopted sessions. New managed sessions switch to native supervision only after the terminal gate passes.
- Final supported use, build, test, packaging, and installation paths require no Python. A temporary Python baseline exists only for isolated migration testing and is removed at cutover. No production Python fallback or permanent dual implementation.
- External user projects and user-supplied framework executables may use any language. Preserve support for Python projects, including their dependency detection. Do not delete unrelated files or inert fixtures just because they contain Python text.

## Contracts to preserve

Read `docs/spec/00-architecture.md`, `docs/spec/cli.md`, `docs/protocol.md`, the relevant deeper specs, `AGENTS.md`, and applicable client instructions before assigning work.

Preserve command names and flags, JSON envelopes, exit meanings, error codes, dry runs, caller restrictions, capability checks, exact answer text, runtime session identity, framework extensibility, host routing, attachment limits, and move outcomes. Existing consumers must continue to work. Version new internal service and supervisor protocols independently from the public `airship/v1` contract.

Gate 0 generates a coverage ledger from the current command catalog, error registry, schemas, framework entry points, installer flows, and client invocations. Every row names its owner, black-box scenario, implementation status, and evidence. Include providers and credential handling, usage, discovery, transcript paging, queued messages, interrupt, attachments, adoption, refresh, notifications, host setup, mobile, uninstall, and recovery. No command disappears through omission.

Python function signatures are not Rust interfaces. Preserve observable behavior through language-neutral tests. A baseline disagreement is resolved against the specifications and desired behavior; known bugs do not become requirements merely because the old code exhibits them. Record intentional changes explicitly and keep them out of unrelated parity work.

Gate 0 replaces the Python-only, stdlib-only, no-daemon, file-writer, scheduler, zipapp, and Python signature rules in the authoritative docs. It defines the new module boundaries, service lifecycle, storage ownership, authorization path, and generated catalog. Do not leave contradictory rules for later agents to interpret.

## Runtime architecture

```text
Swift clients and scripts
          |
      Rust CLI
          |
 private local socket
          |
     host service -------- SSH bridge -------- remote host service
          |
          +-- state and event transactions
          +-- runtime observations and operation scheduling
          +-- detached terminal supervisors
          +-- existing or adopted tmux sessions
```

### Service and operations

The service is the only normal writer of mutable host state. Offline migration and repair require the same exclusive ownership lock. Do not introduce a second execution path that writes state directly when the service is unavailable.

Keep `help`, `version`, command/schema discovery, and explicit offline diagnostics usable without the service. Ordinary reads never install services or start agents. Define unavailable-service responses and recovery commands in the catalog. Normal initialization replaces periodic tick services with the host service through the existing tracked installation flow. `init --no-scheduler` continues to prevent native service installation; tests explicitly start foreground services in isolated homes.

Represent long operations as durable records with explicit phases, request identity, cancellation behavior, and terminal outcomes. Commit intent before an external side effect; reconcile after a crash. Retrying an operation with the same identity returns or resumes that operation. Reusing an identity with a different caller or payload is refused.

Idempotent RPC acceptance does not guarantee exactly-once input to an external agent. Preserve unknown-delivery outcomes. Never automatically resend an uncertain prompt, answer, or terminal submit. Acknowledgement, cancellation, client disconnect, and service shutdown must have separate documented meanings.

Use structured asynchronous tasks, deadlines, cancellation, and tracked shutdown. Blocking filesystem, SQLite, Git, and process work must not block the asynchronous executor. Bound work queues and concurrency; do not create an unbounded task or thread per request. Service restart must preserve running agent processes and queued durable work.

### Identity and permissions

Resolve local caller identity from authenticated OS peer credentials and verified process ancestry, including PID reuse checks. Do not accept an operator claim, unit name, or PID merely because it appears in request JSON. Preserve the stricter caller resolution and parent identity rules of the current CLI.

Before multiplexing SSH requests, specify how the origin service verifies the caller and binds delegated identity to an authenticated host channel. The destination must preserve restrictions and reject untrusted forwarding claims, replay, and privilege escalation. A raw invocation of an internal bridge must not become an operator bypass.

Socket permissions and a same-user token do not distinguish managed agents from the operator. Test direct socket access, cleared environment variables, forged identities, process ancestry changes, stale connections, and forwarded operator commands. Fail closed for privileged operations when provenance cannot be established. Document that this is an application permission boundary, not a sandbox against arbitrary malicious code with full access to the same OS account.

Keep credentials out of event records, command arguments, errors, and logs. Preserve native credential-store access and the runtime authentication context. Service adoption must not silently change the bootstrap context in which authenticated runtimes run.

### Storage and events

Use one SQLite writer on a dedicated execution context, short transactions, WAL, bounded readers, and explicit checkpoint and retention policies. Keep the database on a supported local filesystem. Use durable commit settings for acknowledged state changes; never disable durability to meet a speed target. Pin a supported, patched SQLite build. [SQLite WAL documentation](https://www.sqlite.org/wal.html)

Write each state transition and its event in the same transaction. Publish only committed events. Keep ordinary relational state plus a durable event log; do not build a general event-sourcing framework. Large attachments, terminal buffers, and transcript bodies do not belong in the control event log.

Give each host a stable event cursor containing database generation and sequence. Define snapshot watermarks and the atomic replay-to-live handoff so a reconnect cannot miss changes. Clients deduplicate replayed events; expired cursors cause a bounded snapshot resynchronization. Sequence values from different hosts are not globally comparable.

Serialize a payload once for subscribers with equivalent visibility. Bound every subscriber by event count, retained bytes, maximum frame size, and time spent behind. A slow client is disconnected or explicitly resynchronized; it cannot stall the producer or silently miss control events. Keep transient terminal output separate from durable control events. A bounded channel reporting lag must trigger recovery, not ignored errors. [Tokio channel behavior](https://docs.rs/tokio/latest/tokio/sync/broadcast/index.html)

Subscribe to runtime hooks, native protocol events, terminal output, process exits, and filesystem notifications. Parse appended transcript bytes once and share results across clients. Handle rotation, truncation, incomplete records, watcher overflow, and missed events. Retain low-frequency reconciliation and adaptive polling only where the upstream interface requires it. File notifications are hints, not an authoritative journal. [Filesystem notification limitations](https://docs.rs/notify/latest/notify/)

### Terminals and host transport

Initially retain tmux as the process owner and add streaming observations where supported. Preserve foreign-socket read-only behavior and explicit adoption. Do not rewrite the terminal subsystem while bringing up the service.

The final native supervisor owns one managed unit's PTY and process tree. It survives client and service disconnects, supports authenticated reattachment, and records a verified process identity. Explicit stop or uninstall policy controls termination. A stale PID alone never authorizes signaling a process.

Use maintained PTY and terminal parser dependencies. Do not implement an emulator, SSH library, crypto, or database. Select and pin the terminal parser after validating existing screen fixtures, alternate-screen behavior, Unicode, resize, and runtime dialogs. The supervisor must continue draining output with no viewers, keep bounded replay and screen state, isolate slow readers, and expose an offset or snapshot resynchronization path.

Prove full-screen attachment, stdin EOF, signals, process groups, resize, reconnect, scrollback, shell attachment, output pressure, ready gates, and orphan recovery before making native supervision the default. Existing tmux sessions remain valid without being killed or silently relaunched. Do not introduce a third backend or speculative Windows support in this migration.

Reuse SSH connections and persistent framed bridges, with bounded requests, streams, cancellation, and reconnect backoff. Request IDs route responses. Keep terminal streams isolated from control traffic so one bulk transfer cannot starve decisions. A broken channel means an unknown outcome, not proof that a remote operation failed. Preserve controller-routed move transfers and existing SSH configuration ownership.

## Rust structure and dependencies

Start with four production crates and one development crate. Modules, not extra crates, divide agent ownership.

| Crate | Responsibility |
|---|---|
| `airship-protocol` | Typed wire records, errors, schemas, protocol versions, command metadata |
| `airship-engine` | Policy-free state machines, storage, host operations, runtimes, transport, framework loading, moves |
| `airship` | Executable, CLI rendering, service composition, bridge and supervisor modes, mobile transport |
| `airship-framework-default` | Built-in working method, runners, and hooks; no dependency from the engine |
| `xtask` | Contract generation, fake runtimes, integration harness, scrub, benchmarks, packaging and release checks |

Use a pinned stable Rust toolchain and committed Cargo.lock. Initial library choices are Tokio, Serde, a catalog-backed CLI parser, rusqlite with bundled SQLite, filesystem notifications, tracing, and maintained PTY/process wrappers. Select exact versions and minimal features in Gate 0. Prefer one implementation of each capability; do not add an ORM, actor framework, plugin runtime, or generic service framework.

Keep state transitions independent of I/O so they can be tested deterministically. Use concrete modules by default and traits where an actual adapter or injected clock, process runner, or transport is needed. Do not create a generic repository layer, universal event abstraction, or wrapper that only forwards every call.

The command catalog remains the single source for parsing, help, JSON discovery, safety metadata, and generated CLI docs. Generate schemas from the same typed records or verify a deliberately maintained schema contract; never hand-maintain competing shape definitions.

Enforce crate dependencies and engine module boundaries mechanically. Framework roles, tiers, concrete model IDs, and provider-specific branching stay outside policy-free modules. Logs go through a redacting sink; libraries do not print envelopes or exit. Coordinate task cancellation and join outstanding work during shutdown. [Tokio shutdown guidance](https://tokio.rs/tokio/topics/shutdown)

## Original implementation and code discipline

- Implement from Airship's contracts, synthetic scenarios, and general engineering patterns. Existing Airship source may clarify behavior; do not translate its modules line by line.
- Do not copy, translate, paraphrase into code, or imitate another product's source structure, identifiers, fixtures, documentation, or tests. Do not give implementation agents other products' repositories or excerpts. Product comparisons and names do not belong in source, docs, tests, PR descriptions, or commits for this work.
- Read official language and dependency documentation as needed. Normal dependencies are allowed; copied implementation snippets are not. Preserve required licenses and notices. Do not claim a legally certified clean-room process.
- Add no explanatory source comments, doc-comments, TODOs, FIXME markers, or commented-out code. Put necessary invariants and protocol explanations in the short owning specification. Preserve mandatory existing legal notices.
- Forbid unsafe code in first-party crates. Use reviewed safe library interfaces for OS operations. Do not quietly relax this to work around a dependency limitation.
- No production `unwrap`, `expect`, `todo!`, or `unimplemented!`. Avoid panics for recoverable input, transport, runtime, and storage errors. No broad lint suppressions.
- No speculative features, extension points, caches, compatibility flags, alternate implementations, or dependencies. A cache needs a measured purpose, an invalidation rule, a bound, and a test.
- No unused public API, empty scaffolding, pass-through modules, duplicate state authorities, generated explanatory essays, or separate frameworks for testing mocks.
- Test outcomes, concurrency boundaries, and failure recovery. Do not write tests that merely repeat implementation structure. Do not delete a failing assertion or weaken a gate to make a lane pass.

## Swarm organization

Use one coordinator, at most six concurrent implementation workers, one independent compatibility reviewer, and one independent recovery/permissions reviewer. Add workers only when there are independent ready tasks. Do not divide the project evenly by old Python files.

The coordinator owns the integration branch, coverage ledger, task dependencies, shared interfaces, and merge order. Workers get separate worktrees on `codex/rust-<task>` branches and explicit file ownership. Only the coordinator integrates changes and edits the root manifests, lockfile, shared protocol, and architecture decisions after Gate 0. Workers request small interface changes with affected consumers; the coordinator lands them before dependent work continues.

| Lane | Owned work | Must demonstrate |
|---|---|---|
| Contracts and harness | Catalog, fixtures, black-box runner, parity ledger | Every existing capability has a scenario and owner; Rust harness can drive either implementation in disposable homes |
| Service and storage | Service lifecycle, database, event log, replay, scheduling | Exclusive writer, durable acknowledgements, restart recovery, bounded queues, no event gaps |
| Host and transport | Caller verification, SSH bridges, process identity, installation lifecycle | Agent restrictions survive IPC and SSH; cancellation and disconnect never fabricate a definite result |
| Runtime adapters | Each supported runtime, transcripts, hooks, login, discovery, usage, providers | Exact session and permission semantics; fixture parity; no real runtime execution in tests |
| Units and delivery | Units, placement, decisions, queue, attachments, refresh, interrupts | No duplicate uncertain delivery; revision checks and input gates survive races and restarts |
| Moves and repositories | Git/worktrees, export, prepare, fencing, commit, rollback, recovery | Every existing move guarantee and crash point; no simultaneous live copies or unverified deletion |
| Frameworks and tools | Built-in framework, generators, scrub, package metadata | No first-party Python runner; policy stays out of engine modules |
| Terminal supervision | Native PTY process owner, replay, screen state, attach | Sessions survive service upgrades and reconnect without lost state or stalled output |
| Clients and release | Swift integration, mobile transport, installer, artifact matrix | Existing clients decode correctly; clean machines install and run with no Python |

These are ownership lanes, not nine simultaneous coding agents. Split runtime adapters into separate tasks only after their shared interface is fixed. Start terminal, client, and release work when their dependencies exist.

Every task contains a base commit, dependencies, owned files, contract references, acceptance scenarios, test commands, and non-goals. A worker may not change a shared interface or another lane's files to make its own tests pass. A blocked dependency is reported to the coordinator; it is not replaced by a permanent stub.

Integrate small complete capabilities. Rebase onto the current integration commit, run focused checks, obtain the independent review appropriate to the risk, and then run integration checks on the resulting commit. Tests from an earlier branch head do not qualify the merged result. Keep a single coordinator-owned ledger instead of competing status documents.

Use separate build directories per worktree, bounded Cargo jobs, and a small number of build executors. Schedule heavy builds on provisioned build machines; do not multiply compiler jobs by the number of agents. Run native platform tests where the platform APIs exist. Signing and publishing remain in the existing authorized release flow.

## Work waves and gates

| Wave | Work and parallelism | Gate to proceed |
|---|---|---|
| 0 | Inventory behavior and Python usage; capture baseline; define IPC identity, service lifecycle, storage migration, terminal contract, crate boundaries and budgets | Updated authoritative specs, frozen public contracts, complete coverage ledger, baseline receipts, and independently reviewed permission/migration design |
| 1 | Build a walking implementation: CLI to service to SQLite transaction to event to CLI stream; fake runtime; one read and one mutation | Real executable path works; concurrent service startup, crash after commit, lost response, replay handoff, and denied managed caller pass |
| 2 | Parallel host/transport, runtime adapters, units/delivery, framework and tooling work over those interfaces | Runtime and unit parity using tmux; persistent observation; no service restart loses a unit, decision or queue entry |
| 3 | Moves and repositories plus state migration and mixed-version checks; independent fault injection | Full move crash matrix, safe migration interruption, restart reconciliation, rollback rules, and version-skew refusal pass |
| 4 | Native supervisors; Swift/mobile integration; release packaging in separate lanes | Native terminal gate passes on each platform; existing tmux adoption remains correct; client and installation parity passes |
| 5 | Remove Python implementation and harness after independent replacement coverage; run complete native matrix and soak | Zero required Python execution; all capability rows complete; performance, recovery, scrub, and packaging gates pass on the integrated candidate |

No wave is complete because its agents report completion. The coordinator advances only on recorded evidence. Implementation and review disagreements are resolved against the owning spec and reproducible scenarios. Never let downstream agents invent behavior while waiting for a contract decision.

## Migration and cutover

Develop the Rust implementation on an integration branch with isolated homes. The existing Python executable is a temporary black-box reference for synthetic scenarios, not a production shadow writer. Never run both implementations against a real Airship home.

Build a resumable importer with a dry run, manifest, checksums, and verified backup. Preserve session IDs, decisions, queue order, ownership, installed-file records, permissions, framework state, history, attachments, and moves. Do not import an active move into a different protocol mid-transaction; require it to reach a safe terminal state before cutover.

Cutover acquires exclusive ownership, quiesces legacy writers and hooks, captures a final consistent snapshot, builds and validates the new store, atomically changes the executable/service selection, and enables Rust writers. Define how late hooks are rejected or held and replayed during the boundary. Any uncertain legacy delivery blocks cutover until its outcome is resolved. Agent processes may remain alive only when their writers can be safely fenced and their sessions reattached.

After the Rust store accepts new mutations, restoring an old backup is not a safe downgrade: it would discard new state. Preserve the new store, stop incompatible writers, and use a verified reverse exporter if one has been implemented; otherwise offer forward repair. Do not advertise automatic rollback beyond the boundary where it is actually lossless.

Negotiate host protocol, schema, supervisor protocol, and capabilities before operations. Keep ordinary supported mixed-version reads working where explicitly tested. Refuse moves and mutations whose peer versions cannot preserve guarantees. Upgrade paths must not silently restart a different runtime session.

Preserve the public installer URL and documented release entry points. Publish native assets under explicit platform names with verified checksums, and update the installer and package formulas. Never place native bytes under the old `.pyz` name. Keep previously published artifacts intact and document the migration of version-pinned consumers.

Make the final release build, installer, framework examples, Swift fixture generation, iOS checks, scrub scan, and integration matrix work when Python is absent from the execution environment. Scan tracked first-party files and process executions; do not rewrite git history or modify unrelated untracked outputs. Update generated docs and translations that would otherwise instruct users to install Python.

## Performance and resource gates

The numbers below are proposed acceptance budgets, not measured results. Wave 0 records the baseline and freezes a reproducible benchmark profile before implementation. Only the coordinator may revise a budget, with recorded rationale and review; workers cannot loosen targets to close tickets.

Use optimized release builds on a named reference class, with fixed synthetic data. Separate process startup with a warm filesystem cache from cold filesystem startup. Record p50/p95/p99, CPU, RSS, allocations where useful, open descriptors, process counts, and raw results. Measure the service, supervisors, clients, and external agents separately; also report the combined Airship-owned footprint.

| Metric | Initial budget and measurement boundary |
|---|---|
| Fresh `version` and `help` process | p95 at most 20 ms with warm filesystem cache, no service dependency |
| Warm local status request | p95 at most 25 ms for 100 synthetic idle units, including CLI startup and decoding; no fresh upstream probes |
| Observation to published update | p95 at most 50 ms after the local event or transcript bytes become available; UI rendering measured separately |
| Remote control overhead | p95 at most one measured network round trip plus 100 ms over an established bridge; exclude upstream agent work |
| Move latency | Per `docs/spec/moves.md` §12.6 on a LAN host with a dir or git workspace under 50 MB: preflight p95 at most 5 s; recorded turn end to freeze start p95 at most 2 s; freeze to destination verified and live p95 at most 15 s. Measured end to end with a synthetic runtime over the established bridge, with pre-copy, `wait_reason`, fail-fast export and context-fit checks enabled; Gate 3 acceptance |
| Idle host service | RSS at most 64 MiB with no units; at most 128 MiB with 100 idle synthetic unit records and bounded metadata |
| Idle native supervisor | RSS at most 16 MiB with the specified bounded terminal fixture, excluding the child agent |
| Idle CPU | Service plus 100 idle synthetic native supervisors below 1% of one core averaged over 10 minutes; report wakeups and any reconciliation separately |
| Slow subscriber | One deliberately stalled client does not delay healthy control delivery; its retained bytes stay within the frozen bound |
| Soak | Eight hours of bounded synthetic activity, reconnects, service restarts, and rotation; no sustained memory, descriptor, task, database, or child-process growth after retention stabilizes |

Freeze workload sizes and numeric queue, frame, byte, history, concurrency, and retention limits in Wave 0. Make no throughput claim without an end-to-end workload. Report whether a speedup came from native execution, less work, fewer subprocesses, or changed freshness guarantees. Returning stale data faster does not count as equivalent performance.

## Correctness and release gates

- Generate a fault matrix across every durable operation boundary: before/after intent, side effect, commit, event publication, acknowledgement, replay, and reconciliation. Include abrupt termination, disk full, lock contention, clock changes, corrupted input, partial writes, and unreachable peers.
- Preserve the move guarantees: never two active copies; never release unverified source data; never delete changed work; preserve unique commits; recover idempotently after every phase. A timeout is not destination-death evidence.
- Test multi-client races for send, cancel, interrupt, answer, permission changes, adoption, start, and move. Keep exact-once internal claims separate from uncertain external delivery.
- Replay malformed and adversarial runtime records, socket frames, archive paths, attachment races, and stale identities. Test snapshot/replay seams, watcher overflow, queue pressure, cursor expiry, and split frames.
- Run all automated scenarios with synthetic runtimes, disposable homes, closed stdin unless testing attach, timeouts, and explicit disposable sockets. Inject service-manager operations. Temporary HOME does not isolate launchd or systemd.
- Preserve `AIRSHIP_TEST_NO_SERVICES=1` in Rust child processes and enforce it at every native service mutation. Use a process allowlist and platform containment where available; do not replace the Python audit guard with assumptions about PATH alone.
- Validate macOS arm64/x86_64 and Linux arm64/x86_64 artifacts. Choose and test the Linux libc baseline. Native API execution needs native runners or a validated equivalent; cross-compilation alone is not a passing platform test.
- Build the Mac app with a temporary destination and `--no-open`; use synthetic previews and mock sessions. Preserve design-system, accessibility, keyboard, lifecycle, and native terminal behavior. Run the iOS checks and supported SDK builds.
- Require formatting, Clippy with warnings denied, dependency/layer checks, focused tests, full contract/integration tests, source comment policy, first-party unsafe prohibition, dependency/license checks, scrub, and artifact verification. Freeze exact command names in Wave 0, using `cargo xtask` for repository-specific checks.
- Release only when every ledger row is implemented and tested, no required path executes Python, no temporary fallback or stub remains, the integrated candidate meets its budgets, and upgrade/recovery are demonstrated. Prepare a draft release and concrete rollout instructions; publication and live host changes require their existing explicit authorization.

## Worker task template

```text
Objective: implement <capability> for the Airship Rust migration.
Base commit: <sha>
Dependencies already merged: <task ids and commits>
Owned files: <exclusive paths>
Read: AGENTS.md, owning specifications, docs/rust-migration-plan.md, <contract rows>.
Preserve: <observable behavior, permissions, wire shapes, and failure outcomes>.
Implement: <one complete capability and its concrete inputs/outputs>.
Acceptance: <black-box scenarios, failure cases, and applicable budgets>.
Validation commands: <commands against disposable fixtures>.
Non-goals: <adjacent work owned by others>.

Write original Rust from these contracts. Do not consult other product repositories,
copy source, mimic their structure, or mention them in artifacts. No source comments,
doc-comments, TODOs, stubs, speculative abstractions, broad lint suppressions,
production unwrap/expect, or first-party unsafe. Preserve required legal notices.
Keep dependencies minimal and request shared changes through the coordinator.
Never touch real runtime state, existing sockets, user services, or installed apps.
Do not weaken tests, change budgets, or update goldens merely to accept new output.
If blocked, report the missing contract and continue only independent owned work.
Return commit, changed behavior, exact checks and results, remaining limits,
and any interface request. Do not claim completion without the acceptance evidence.
```

## Coordinator launch instruction

```text
Execute docs/rust-migration-plan.md through gated work waves. Start with Wave 0.
Create an isolated integration branch and a single coverage/task ledger.
Assign one worker to contract inventory and baseline capture, one to the service,
identity and migration specification, and an independent reviewer to challenge both.
Do not launch broad implementation until Gate 0 is satisfied.

Keep at most six independent implementation workers active. Give every worker
exclusive file ownership, a base commit, dependencies, acceptance tests and non-goals.
Use separate worktrees. Integrate small complete changes, review risky boundaries
independently, and verify the integrated commit before releasing dependent tasks.
You own shared interfaces, manifests, lockfile, merge order and gate decisions.

Finish the native implementation and remove required Python execution only after
complete parity and recovery coverage. Preserve Swift clients, public contracts,
policy boundaries and isolated testing. Prepare a verified draft release.
Do not deploy to live hosts, alter real services, sign with private credentials,
or publish without the corresponding explicit authorization.
```
