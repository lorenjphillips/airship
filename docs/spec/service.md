# Host service, identity, storage and cutover

This specification owns private IPC, authorization evidence, persistent service lifecycle, storage/event ordering, uncertain effects, offline migration and resource bounds. Public commands/envelopes remain owned by [cli.md](cli.md) and [protocol.md](../protocol.md). This is the native implementation target; the frozen legacy reference is not a competing architecture.

## 1. Crates and allowed module edges

Four production crates and one development crate, exactly as the migration plan names them:

- `airship-protocol`: `catalog`, `public`, `ipc`, `errors`, `schema`. Serde records and command/flag safety metadata; no paths, processes, sockets, databases, runtimes or framework implementation. Stable `CommandId` is a typed enum with explicit wire strings; an exhaustive executable dispatcher maps it to behavior. No separately maintained flags in CLI derive structs.
- `airship-engine`: `paths`, `folders`, `config`, `identity`, `host`, `secrets`, `storage`, `operations`, `events`, `units`, `delivery`, `decisions`, `observations`, `runtimes`, `repo`, `moves`, `checkpoints`, `framework`, `transport`, `install`. Publicly exposed seams are only ones used by executable composition/tests; internal visibility stays `pub(crate)` or private. Runtime-name branching only in `runtimes`. Framework working-method policy stays out of units/delivery/moves/repo/runtime modules.
- `airship`: sole executable; `cli`, `service`, `bridge`, later `supervisor`, `mobile`. Owns clap construction from catalog, public rendering, process modes, redacted tracing subscriber, task composition and shutdown. Engine libraries return errors; no printing/exiting.
- `airship-framework-default`: built-in framework executables/data. It may depend on protocol for wire formats; executable composition dispatches its modes. Engine never imports it and it never imports engine internals. User frameworks retain the executable JSON contract and arbitrary implementation languages.
- `xtask`: generator, synthetic runtime/SSH/process/service-manager fixtures, contract harness, boundary/scrub/license checks, packaging and benchmark tools. Not a dependency of production crates.

Engine module dependency order: paths and protocol types → config/host/identity/runtime adapters/repo/framework loader → storage transaction primitives and transport → domain operations → service composition in executable. Storage owns schema/SQL and typed concrete DB requests, not domain policy. Domain transition functions return proposed state/events/effect intents without I/O; service jobs apply them under transaction revision checks. Moves invokes existing unit operations; unit code does not import moves. Unit operations use shared move-lease fields to refuse activity rather than callbacks into a move framework. Transport carries typed commands without implementing their policy.

`folders` depends only on paths and protocol types for bounded read-only directory discovery;
service composition performs caller authorization and chooses the destination account home.

Mechanically check crate graph with Cargo metadata and module imports with `cargo xtask lint-boundary`; prohibit runtime strings and framework vocabulary in the same policy-free areas as today. Enforce unsafe prohibition and production panic/comment rules across first-party crates. No generic repositories, actor framework, event-sourcing engine or abstract service bus.

Catalog is one static `CommandSpec` table in protocol: path, arguments and types, conflicts/required groups, defaults, routing, effects, agent-safe guidance, operator requirement including flag/value conditions, internal admission class, streaming/envelope rules, output schema and allowed exits. Clap uses builder API from this table. Parsing produces a typed `Invocation` using catalog constraints; service repeats semantic validation before authorization. Help/discovery/guide/docs share this table. Handler existence is an exhaustive match, not a second metadata registry. `agent_safe` is guidance; enforced authority comes from operator/internal requirements and capability policy.

## 2. Concrete first vertical slice interface shapes

Wire records and catalog belong in protocol, platform evidence in engine identity, and service composition in the executable. These are consumer interfaces, not permission to land unused scaffolding.

```text
Invocation { command: CommandId, arguments: CommandArguments, options: InvocationOptions }
InvocationOptions { dry_run: bool, client: Cli|App, requested_host: HostSelection }
ProcessIdentity { boot_id: String, pid: u32, start: NativeStartIdentity, uid: u32 }
PeerEvidence { process: ProcessIdentity, ancestry: Vec<ProcessIdentity>, coverage: Complete|Incomplete }
VerifiedCaller { principal: Principal, restrictions: Restrictions, evidence: VerificationEvidence }
Principal = Unit { origin_host, unit_id, launch_id } | External { origin_host, process } | Helper { job_id }
VerificationEvidence = Local { peer, unit_root? } | Delegated { peer_host, connection_id, original_evidence_digest }
AuthorizedCommand { invocation, caller, principal_key, policy_revision, scope }
RequestKey { random: String, issued_at: u64 }  128 random bits as lowercase hex; Unix seconds
Cursor { generation: String, seq: u64 }    both are host-local; seq encoded decimal string on wire
OperationId(String)                        op- plus 128 random bits in lowercase hex
OperationPhase = Accepted|Running|Waiting|Succeeded|Failed|Cancelled|DeliveryUnknown
EffectOutcome = NotAttempted|Confirmed { receipt }|Unknown { attempt_id }
CommitReceipt { operation_id, cursor, result }
```

`VerifiedCaller` and `AuthorizedCommand` have private fields/constructors outside identity/authorization. They do not implement deserialization. Delegation uses a separate deserializable record that identity validates before constructing authority. Unit IDs are immutable internal IDs; public name is resolved to that ID and parent is taken from caller, never invocation/framework output.

```text
identity::verify_local(peer_cred, process_inspector, managed_roots) -> Result<VerifiedCaller>
identity::verify_delegate(authenticated_channel, delegation, local_restrictions) -> Result<VerifiedCaller>
operations::authorize(caller, invocation, current_policy) -> Result<AuthorizedCommand>
operations::accept(authorized, request_key, expected_revisions) -> Future<Result<Acceptance>>
storage::Writer::submit(DbRequest) -> Future<Result<DbReply>>
events::subscribe(authorized_view, cursor?) -> Future<Result<Subscription>>
delivery::transition(state, DeliveryObservation) -> Result<DeliveryTransition>
```

The concrete `DbRequest` enum initially contains `ReadStatus`, `CreateDecision`, `LookupOperation`, `SnapshotAndSubscribe`, and schema/init maintenance operations required by those calls. Add operations only with consumers. Domain SQL requests carry checked authorization context, expected revisions and request identity; no generic SQL execution RPC. Storage calls from callbacks do not recursively block the writer.

The first vertical slice is: offline version/help/catalog/schema; explicitly started foreground service; `status --brief` and `whoami`; `ask --as sample --question ... --rec ...` from a verified external caller; transaction creates decision plus operation result plus event; status watch presents existing public full-host event. Synthetic managed caller exercises `answer --operator` denial before dispatch, even though successful answer execution belongs to delivery wave. A denied command need not have a success implementation, but must not be represented as a successful stub. Other commands stay ledger-incomplete until implemented; no parity claim for an unsupported command.

## 3. Local identity and the account boundary

At accept, obtain OS peer credentials from the socket itself, require owner UID, require PID, and inspect that PID's native start identity. Linux uses `SO_PEERCRED`, `/proc/<pid>/stat` start ticks plus kernel boot identity, UID and PPID. macOS needs both UID/GID and peer PID (`LOCAL_PEERPID`); UID-only `getpeereid` is insufficient. Tokio's documented `peer_cred`/`UCred::pid` support macOS and Linux; check `None`/errors and refuse privileged work rather than substituting JSON PID. macOS process info uses safe libproc BSD process metadata including native start seconds/microseconds, parent and UID; host boot identity is kern.bootsessionuuid from a bounded read-only native sysctl query, never a client field. The verified boot UUID may be cached for the inspecting process lifetime; PID, native start, UID and executable metadata remain fresh. Do not infer identity from whitespace-split `ps` argv, command basename or timestamp rounded to seconds. No first-party FFI unsafe is authorized.

Sample the peer and each ancestry link, then re-read them before admission; a PID/start/PPID mismatch or inaccessible/missing link invalidates the proof. Include peer itself when comparing managed roots. Managed roots are launch-generation records associated with verified tmux pane root identities, including adopted watched panes; pane tags/hints alone cannot establish a different unit or external authority. Match to the deepest verified root; intersect all applicable restrictions. A oneshot restriction cannot be removed by an inbox cap. Parent identity comes from this proof, and survives remote delegation.

Connections do not permanently authenticate their first client. Before each accepted mutation, revalidate peer liveness/start/ancestry, unit launch generation and current policy. A formerly managed connection remains managed or is closed; it never becomes external when its root disappears. Accepted operations retain their original identity; service job helpers have narrowly scoped job authority. Cancel/reconnect do not reattribute parentage. Do not offer a local multiplexing helper that turns every request into the helper's operator identity. Local apps originate their own sockets; remote multiplexing is only behind the authenticated origin service.

Environment hints can identify a stricter candidate but cannot grant external/operator status or change a verified unit. Cleared hints leave kernel ancestry enforcement intact. Request fields `caller`, `operator_identity`, `pid`, `unit`, `caps`, `forwarded` are rejected as unknown authority fields in public request headers; an ordinary target unit argument is not an identity claim. `--operator` remains required where catalogued and is never proof. `AIRSHIP_CLIENT=app` is an audit/notification hint, not authority. Socket 0600 and home/run 0700 prevent other users' access, but do not distinguish account peers.

Unverified provenance is separate from external. Missing peer PID, inaccessible ancestry, unexpected reparenting, stale process evidence, unresolved adopted roots or bare remote SSH ancestry cause `caller_unverified` for operator actions, protected helper actions and requests that need a verified unit. Read-only public views may run with restricted unverified scope; this never permits provider credentials or internal bridge delegation. `whoami` may preserve public kind `external` with additive `verified:false`, but must show `may.answer:false` and `may.change_permissions:false`, not the external operator defaults. Add this field to the typed public contract deliberately.

Complete current ancestry ending at the ordinary login/session root and containing no managed root is the compatibility definition of a verified external process for ordinary local CLI use. A remote login session is not an ordinary local session: when any verified ancestor's kernel-reported executable path is the system SSH daemon or its per-session helper (the platform sshd binary, or OpenSSH's sshd-session/sshd-auth helpers in their system locations), the caller is bare remote SSH ancestry and resolves Unverified for operator, privileged and unit-requiring requests. The executable path comes from the process inspector (macOS libproc pid path, Linux /proc/<pid>/exe), never from SSH_* environment, argv text or client JSON; an unreadable ancestor executable path is Incomplete coverage. Remote operator use goes through the origin service and authenticated delegation (§4). The walk always continues to PID 1; it never stops at the first ancestor owned by another UID, because a setuid intermediary (for example sudo) between a managed root and the caller must not hide that root. Same-account links require full identity (PID, native start, boot identity, UID/GID, PPID, executable path). Ancestors owned by another UID are identified from records the kernel exposes to any user: on macOS the short BSD record (PROC_PIDT_SHORTBSDINFO: PID, PPID, UID, command name) and the executable path (proc_pidpath); on Linux /proc/<pid>/stat, status and comm (the executable link of another UID's process is not required). Their native start time is not required: liveness and identity across sample and reread are proven by the verified child's unchanged PPID and the ancestor's unchanged PPID, UID and command name, and PID 1 is unique per boot. Failure to read even these records leaves coverage Incomplete. An other-UID ancestor whose executable path (where readable) or command name is the system sshd, sshd-session or sshd-auth marks bare remote SSH ancestry; an unprivileged account cannot create a process owned by another UID with that name. It does not prove the process's entire historical provenance. Known detached managed process identities remain restricted for their lifetime, but polling cannot guarantee observing every double-fork before reparenting. A connection that loses provenance is refused. Inherited or passed descriptors cannot authenticate a new sender: clients must not pass service descriptors, and each mutation requires fresh peer/process proof. Local privileged mutations use fresh one-request connections; reuse for another mutation is refused. Revalidate original kernel peer immediately before acceptance. Kernel socket credentials identify the connector, not an arbitrary later FD holder: deliberate pre-request descriptor transfer while the original peer remains alive is not distinguishable on both supported platforms and is part of the documented same-account limitation. Do not claim to detect it with JSON, timeouts or ancestry polling. Known inheritance after peer death, launch change or provenance loss is refused. Do not advertise this mechanism as preventing all deliberately detached same-user code from appearing external.

The application boundary covers direct socket connections, cleared/forged environment, forged JSON, stale identities and raw bridge invocation. It is not a security sandbox against arbitrary code under the same UID. Such code can read service keys/state, control the user's tmux server, pass authenticated descriptors, inject into same-user processes, invoke another login path or alter binaries. Peer credentials authenticate the account/process, not human intent. An absolute guarantee against that threat needs separate OS principals or enforced runtime sandbox policy with protected service keys and operator admission; it cannot be obtained with a token file, PID polling or TLS. This application-permission model is the supported boundary; stronger OS isolation is outside this migration.

Framework callbacks use the explicit authority table below. Runners remain unit principals and never gain helper or operator identity from cleared environment. Runtime hooks require a verified descendant of the recorded launch plus matching runtime, launch ID and expected session or an explicit starting/clearing session-binding transition. Stale hooks are inert, never writers for a replacement launch. Lifecycle hook wire output remains native and exit 0, including unavailable-service failure; no file-write fallback. StatusLine always chains the configured user command with byte-identical stdin and forwards stdout/stderr/exit status, even on malformed input or collector failure. Add no timeout to that user command. Collection uses the recorded launch identity for sanitized observations.

Launch-root snapshots are admitted only when their unit revision remains unchanged across the
read. Reconciliation can recover a recorded launch while a client connects. Such a conflict
retries the complete snapshot up to three times; continued changes return `service_unavailable`
before caller admission. A stale snapshot never substitutes for current authority. Startup loads
recorded roots and reconciles launches before accepting clients; process, ancestry, SSH and
launch-generation verification remain mandatory after a stable snapshot is obtained.
The CLI preserves this failed hello's `reconciliation` stage and `retryable:true`. Authority
refusals remain nonretryable authentication failures regardless of supplied retry details.

### Callback and runner authority

This table is an intentional compatibility change from treating cleared-environment callbacks
as external operator callers. Identity is recorded before spawn and verified from the helper
process root. Authenticated SSH delegation uses the narrower read scope in §4. Names, target
arguments and environment cannot broaden the recorded served unit or job. Helpers cannot grant
caps to themselves; runtime hooks retain their separate launch/session admission contract.

| Execution context | Verified principal | Allowed local callback operations | Scope and denials |
|---|---|---|---|
| Framework role resolver | Helper{job} | status, ls, show, whoami, guide, transcript, decisions ls/get; ask; send --queue | Reads keep ordinary visibility checks. Ask is attributed to the served unit, or framework label if unit-less. Queued send only to that served unit. |
| Framework tick/status collector | Helper{job} | Same callback set | Same served-unit/framework-label attribution; no unit-less queued send. |
| Refresh/install/move framework hook | Helper{job} | Same callback set | Same served-unit restrictions; hosting a move hook grants no move RPC authority. |
| Framework runner (custom or built-in) | Unit{unit_id,launch_id} | Unit's ordinary caps plus own exec --key, _rehydrate, finish/dependency/provider-step paths | Runner-specific paths bind own unit, current launch and unfinished step. Existing refusal codes cover cross-unit, stale-launch or completed-step calls. A runner is not a Helper. |

Helper callbacks never invoke operator-only commands, permission/provider/config writes, internal
underscore helpers, moves, start, or stop of other units. Their allowed list is exhaustive; they
cannot start/stop even their served unit through an omitted operation. A queued send cannot skip
normal forgery/capability/attachment/queue checks. Ask attribution does not let a helper bypass
its served unit's oneshot/inbox/ask-cap restrictions or change the immutable parent. Decision
admission rereads the served unit's current specification and requires both inbox and ask
capabilities alongside the oneshot restriction.

Service dispatch persists a helper job intent, starts an owned child behind a release barrier,
and waits for that shell's readiness acknowledgement before sampling its native identity. The
writer binds the sampled root and policy revision to the job before release. Registration,
identity reread, cancellation or deadline failure aborts without executing the hook. Both external
entrypoints and executable builtin entrypoints use this boundary; the service process is never a
helper root. A builtin whose bundled framework directory is virtual starts in the canonical
Airship home while retaining its declaring framework directory in the framework environment.

Helper roots are a separate verification set from unit launch roots. Local verification retains
the complete ancestry and launch-root rules above, then intersects recorded helper restrictions.
A completed, expired, recovered, policy-stale or served-launch-stale job cannot grant authority.
Revalidation never promotes a former Helper to External. Public `whoami` retains the compatible
`caller.kind: external` shape with helper-specific `may` values and additive `callback` containing
its job ID and recorded scope. This public representation grants no external operator defaults.

Delegated helper reads authenticate the helper's host against the channel origin. The served
unit retains its original host as attribution, including when a destination resolver serves a
remote unit. That attribution grants no unit or operator authority on either host. Forwarding
retains only the helper's permitted read callbacks; ask, send and all other mutations remain
refused. Delegated Unit authority still requires its served identity to match the authenticated
origin, unit and launch exactly.

`operations::authorize_callback(verified_caller, invocation, target_unit_id)` returns the recorded
callback scope after enforcing the exhaustive table. Delivery resolves an ordinary target to its
immutable local unit ID before calling this API and still applies its normal forgery, capability,
attachment and queue checks. Attribution uses the returned served unit or framework label;
caller-supplied labels and parent fields cannot replace either. `operations::authorize_runner`
checks a current unit/launch/unfinished-step/session record and route; runner persistence and the
route implementation must supply that authoritative record rather than constructing it from
request hints.

The single writer stores runner steps as append-only `(unit, key, revision)` records. Each record
retains the launch, exact native session, runtime, provider, phase and optional completed result.
An intent precedes execution; running and unfinished remain resumable, while finished retains its
result. A repeated unfinished key returns its recorded session, including with `--again`; only a
finished key with `--again` creates another intent. Competing unfinished keys are refused. Launch
replacement appends a new binding for unfinished steps in the same transaction as the checked
unit launch transition, retaining native session identity. Policy, unit and launch are checked
again by the writer before every transition, and the step revision fences concurrent completion.

Never await an external hook while holding the SQLite writer, a DB transaction, unit claim or
input claim. Run hooks on bounded blocking contexts with their existing per-hook deadlines;
synchronous callbacks remain reentrant and a hung hook cannot stall delivery or unrelated work.
Runner exec/finish/provider-step authority survives only checked unit launch/step transitions;
a move preserves the native step/session and rebinds authority to the destination launch.

The optional mobile transport keeps listener ownership in the admitted foreground CLI. The
service writer creates its credential only after verified local operator/controller admission.
Each HTTP operation uses the bridge process's freshly authenticated ordinary private IPC;
bearer credentials never construct a local caller. Token removal or replacement revokes old
connections. The status-only NDJSON stream rechecks the credential before each full status
envelope, emits at most once per second and has no write replay or reconnect queue. Shutdown
closes admission, stops status streams and drains bounded requests before foreground exit.

## 4. SSH delegation and bridge admission

Folder discovery uses the existing catalog-routed `folders` read and authenticated delegation.
The destination requires verified external authority before reading its filesystem; managed,
helper and unverified provenance cannot use it. Directory/home resolution occurs in the
destination service using its own account `HOME`, separately from `AIRSHIP_HOME`. Explicit
empty and home-shortcut launch directories use the same engine path resolver. No origin
account directory enters destination expansion. Canonical folder browsing permits existing
external checkouts; symlink navigation is explicit and returns the resolved destination.
The bounds, cursor invalidation and recovery behavior are owned by cli.md §6. Folder discovery
has no storage/event writes, process creation, credential transfer or skill synchronization.

Use existing SSH aliases/options/ControlMaster and binary path routing. SSH authenticates host/account transport; it does not authenticate that forwarded JSON originated at a service. Add an end-to-end mutually authenticated TLS 1.3 stream inside SSH stdio between origin and destination services. No TCP listener. Destination `_service-bridge` simply relays bounded opaque bytes to `run/bridge.sock`. That socket accepts TLS only and has no ordinary-command fallback. A raw bridge invocation has no service authority until mutual authentication succeeds. CLI never owns the service TLS key or signs caller statements. The service's SSH command independently shell-quotes the pinned peer home as AIRSHIP_HOME and the peer binary path so a custom home cannot fall back to a different account-default socket.

Each host/home gets an independently generated service identity certificate/key. During explicitly authorized init/deploy, pin that host's certificate trust anchor and expected host/home identity through the existing authenticated SSH deployment route; no trust-on-first-request. Use standard certificate validation against the exact per-host anchor, required peer SAN identity and client/server usages; no global CA giving one host authority to impersonate another. Store DER certificate/PKCS#8 key as private home files, never in editable runtime/framework files. Origin service opens TLS itself and checks the destination identity. The local relay holds no key. Rotation/revocation is explicit tracked deployment, closes old channels and invalidates pending delegation. Do not reuse the mobile bearer credential. Same-UID key extraction remains the section 3 limit, not a claim that a file is an operator discriminator.

For unit-initiated remote `start` and `lane`, the origin service reads the verified caller's
current open unit and matching launch from its own snapshot, binds its immutable parent, and
revalidates the caller immediately before forwarding. The optional `served_unit` field on the
private delegated unit principal carries origin host, unit ID, launch ID and parent. The
destination requires that record to match the authenticated origin and principal and retains
the channel/deadline checks; missing or mismatched metadata fails closed. It never looks up a
remote caller in its local unit snapshot. Local callers retain the local snapshot and current
launch checks. The child records a remote parent as `origin_host:unit_id`; local parent IDs
remain unchanged. Invocation fields, environment and framework output cannot supply this proof.
Other delegated commands do not require the optional record.

A destination resolver helper retains the remote served unit's origin, launch and parent in
its persisted scope. The helper writer recognizes that remote scope without substituting a
local unit, and forces its callbacks to read-only; it cannot ask or queue input as a destination
unit with a colliding ID. Existing local helper launch checks remain unchanged. Origin
restrictions still intersect destination restrictions, destination launch policy still applies,
and origin launch revocation before forwarding, expired requests and revoked channels refuse
admission. This is bounded origin verification, not a destination query of remote process state.

Peer trust is an append-only `peer_trust` inventory in SQLite: peer host/home, database generation,
pinned DER certificate, active/rotated/revoked state and monotonic revision. The single writer
exposes `transport::inventory::Request::{InitializeIdentity,Enroll,Rotate,Revoke}` to explicit
init/deploy/host handlers. `Open` loads existing identity and latest enrolled peer revisions; it
never generates a key. The writer shares one transport context, trust store and eight-channel
pool with the service. Peer transitions hold the live trust write lock across the storage commit
and in-memory update; an uncertain update invalidates channel authority. Revocation and rotation
invalidate open channels before their next admission. Events retain only peer identity, revision
and state, never keys or request bodies. Inventory materialization is bounded by the 1 MiB
control payload budget; exceeding it returns store_busy rather than an incomplete trust view.
Expired persisted pins cannot authenticate, while healthy independent peers remain usable.

Delegated Helpers carry origin host, job ID, framework label, optional origin served-unit reference
and the origin-computed allowed read set. The origin revalidates its local job and calls
`authorize_callback` before forwarding. The destination checks the channel and intersects that
set with status, ls, show, whoami, guide, transcript and decisions ls/get. It uses origin attribution
without consulting its own framework jobs. Remote Helpers cannot ask, send, queue or mutate;
origin served-unit authority cannot grant authority over a destination unit. Every Helper field
and the allowed set participate in the canonical request hash.

Unqualified existing-unit and decision targets resolve on the origin first, then through bounded
parallel read probes of inventory hosts. Several matches refuse as ambiguous. An incomplete
inventory search returns partial with original per-host errors before forwarding any mutation.
Controller commands and host-parameter commands retain their origin execution even when their
target names another host. Catalog-authorized fan-out mutations relay each host's Accepted frame
before its external work; per-host failures retain the operation ID and host-qualified inspection
command. Answered doctor and framework check reports retain their validation exit and all checks;
only missing reports turn those aggregates into partial results.

A delegated unit scope is checked against the destination's current immutable unit ID before
shared dispatch. A name is resolved once and replaced with that ID; a missing, different or
non-unit target refuses admission. A routed status watch is owned by the origin service: one
long-lived authenticated channel per remote host carries freshly verified bounded status reads
with presentation at the requested interval and control reads at most 20 seconds apart to keep
an authenticated stream within its idle deadline. Refresh triggers a new read on every host,
stdin EOF has no effect, and every read revalidates the original caller, channel and pinned revision. Host errors preserve
their original code and do not overwrite the last successful host frame. Local subscription
refresh and routed refresh use the same CLI input handling.

An optional UTF-8 delegated body is limited by the 1 MiB canonical payload and complete frame
bounds, including encoding overhead. Presence and exact bytes participate in the versioned hash;
empty and absent differ. Ordinary local request frames reject any body field. Service-side
internal host-apply dispatch receives this authenticated input rather than opening CLI-owned
transport or trusting a body supplied through local authority headers.

After TLS handshake, negotiate protocol and fresh random `connection_id`; disable TLS 0-RTT. Each delegated request includes `origin_host`, `destination_host`, origin database generation, connection ID, strictly increasing channel sequence, command/payload, request key, remaining deadline, target scope and the origin-verified caller/launch/caps/policy revision. TLS authenticates the whole record; no hand-built signatures/MACs. Destination validates enrollment, exact binding, sequence, scope, supported versions and restrictions before constructing VerifiedCaller. Never accept `external` from a local relay process or `AIRSHIP_CALLER` environment. The stricter of origin/local recognized restrictions wins; destination policy still controls target permissions. Origin host may delegate only for its own callers/jobs; it cannot assert another origin host. Default forwarded hop count is one; the documented plain doctor peer probe is a separate read-only scoped request, and controller-routed move calls are separate controller service operations, not arbitrary forwarding.

Reconnect creates a new connection binding; old frames cannot replay there. A retransmitted logical request uses the same request key and origin principal, then deduplicates in SQLite. Sequence replay is a channel error; logical retry with a new valid channel sequence is permitted. Channels are per host/home and epoch, bounded and tracked by the service; raw remote command execution using an unverified sshd-descendant CLI cannot become a privileged external caller. Existing remote privileged operations must route through origin service. During transition, do not permit legacy env-based privileged SSH as a fallback. Supported mixed-version reads may use an explicitly read-only legacy adapter; mutations/moves require negotiated contracts.

Bulk move/attachment streams and terminal sessions use separate SSH/TLS streams and semaphores from control requests. Driver remains stream relay; source/destination do not establish a move data connection to each other. Bulk channels carry job-bound authority with move/upload ID, manifest digest, byte limit and destination; they cannot run catalog operations.

## 5. IPC and lifecycle

Plain command lanes persist their resolved argv and optional worktree ownership in the launch
specification before effects. Their runtime is null and process kind is command; they have no
framework runner authority. The client supplies bounded absolute `caller_cwd` invocation metadata
for lane launch directory resolution; it conveys a path, never identity or permission. Relative
explicit cwd values are normalized at the client. Delegation retains this metadata. Git worktree
creation runs on the blocking pool after job acceptance, using a unique unit/request branch and
path with a pinned base commit. Recovery accepts only the matching branch and common repository.
Closing removes an owned worktree only after terminal teardown, with no dirty, untracked or ignored
files and no commits outside the source HEAD; otherwise it preserves the worktree and branch.
Each launch writes its own exit/finished result artifact, bound to the launch ID. Observations expose
that result after restart; terminal ownership reconciliation finishes the unit and releases capacity.
Provider metadata publication through delegated host apply must be acknowledged before forwarding
the corresponding bounded secret input. Hosts omitted from a bounded publication batch remain stale.

Explicit session starts persist worktree intent in the same launch specification and lifecycle
job. The destination service plans the source/common repository identity, pinned commit, branch
and path before Begin; only a ready job may provision Git on the blocking pool. Recovered ready
jobs verify the checkout's branch, canonical root, common repository identity and administrative
backlink. Initialization or index locks keep preparation unresolved. Existing user files and
branches are never reset or removed to finish preparation. Session close retains the checkout
and ownership in the saved launch for history resume. Move destinations use their existing
workspace journal rather than replaying the source host's worktree intent.

Internal protocol `airship-service/1`, independently versioned from public `airship/v1`, framework/move APIs and future `airship-supervisor/1`. Four-byte unsigned big-endian payload length followed by UTF-8 JSON, maximum 1 MiB. Before allocation reject zero/oversized length, malformed UTF-8, excessive nesting (>64), duplicate object keys, unknown security-sensitive fields and unsupported kind/version. No shell command strings. Blob streams have separate bounded chunk frames and operation ownership; no base64 attachments in control JSON. Command text larger than 512 KiB uses the chunked text route below rather than exceeding a control frame.

```text
Hello { protocol, supported_minor, host_id, generation, capabilities, limits }
Request { kind:"request", id, generation, request_key?, timeout_ms, invocation, secret_input? }
Accepted { kind:"accepted", id, operation_id, cursor }
ProviderExecution { kind:"provider_execution", id, argv, secret_input }
Reply { kind:"reply", id, exit, envelope: PublicEnvelope, operation_id? }
Subscribe { kind:"subscribe", id, view, cursor? }
SnapshotBegin { id, generation, watermark }
SnapshotChunk { id, chunk_index, data }
SnapshotEnd { id, watermark }
Event { id, cursor, entity_kind, entity_id, revision, type, data }
CaughtUp { id, cursor }
Cancel { id, operation_id }
ResyncRequired { id, reason, earliest_cursor }
```

`secret_input` is an optional bounded private string separate from invocation maps. Only
`providers key --stdin` and `providers add --stdin` accept it; dry runs reject the field
and never consume stdin. The client removes one final newline (and preceding carriage
return), then requires 1–8192 UTF-8 bytes without control characters. Service decoding
repeats that validation. Debug output is redacted. Delegated provider stdin writes carry
this bounded value as a JSON string in the authenticated private delegated body; the destination
decodes it into the same private input channel before provider admission. Delegated request
hashing binds the command and secret presence, excluding secret bytes. Delegated debug output
redacts every body. The value never enters caller metadata, canonical requests, operations,
audit, events, diagnostics or logs. Provider metadata publication retains its controller scope;
unsupported remote metadata routing still refuses. Credential mutation intent contains only
provider id and removal intent. A repeated completed request returns the original
result; an uncertain write is never replayed automatically.

Wire field types: request IDs are client-chosen strings unique per connection; `Hello.supported_minor` is an array of u32; snapshot watermarks and `earliest_cursor` are Cursor objects; `limits`, subscription `view` and event `data` are JSON objects whose keys are owned by the consuming slice; `Invocation.arguments` and `Invocation.options` are JSON object maps keyed by the catalog's argument names, validated by catalog admission rather than per-command wire schemas. Peers parse frames only through the protocol codec, which owns length, depth, duplicate-key and authority-field rejection. All requests have per-connection unique IDs. Mutations require a durable request key; ordinary CLI generates one per invocation. Reads do not create operation rows. Service validates exit/envelope consistency; public output remains exactly one final envelope after documented JSONL events, with hook/attach/raw-schema exceptions retained. Status watch translates internal snapshot and deltas to existing full host frames; respects interval coalescing, stdin `refresh` and stdin EOF behavior. CLI continues consuming updates to prevent backpressure and coalesces presentation only, without omitting current host state. No public replacement with internal Event records.

Provider execution uses a separate private reply, never a public envelope. It is local-only
and available only to the verified process of the exact saved launch (or the bound
unfinished runner step). The writer compares provider, endpoint, native argv and launch
identity against the saved receipt, commits a one-use credential delivery intent, and
then reads the host key. Unknown delivery is never retried. The raw helper installs the
key in the native environment and executes the saved argv; runner-step output is
redacted before it reaches files. Debug output redacts the private credential field.

An established subscription may stay idle indefinitely in either direction; the 30-second frame deadline starts at the first byte of a frame, so a stalled frame still fails while a quiet watch does not. Incoming requests keep the deadline across the whole receive. Move replies use the bounded command wait while idle and retain the 30-second limit once a reply frame begins. Move and Move resume allow 180 seconds; Move wait allows its requested duration plus 60 seconds, with a 120-second default service wait. Authenticated bridge admission and forwarding enforce these same command limits, including internal Move commit; ordinary requests retain their existing bounds. Only private read/subscription connections may multiplex local requests; privileged local mutations use fresh single-request connections. The global/per-connection in-flight bounds also apply to multiplexed service bridges.

Local client connection, hello send and hello receive each have a five-second deadline. The client verifies the peer UID/PID and hello version, host and generation. Failures retain a redacted stage and reason, including missing socket, refused connection, permission denial, deadline, disconnected transport, invalid hello and authentication refusal. Authentication refusal retains its registered error code. No socket path, raw manager output or credential is included in these diagnostics. Safe catalog reads may reconnect twice with 150/300 ms backoff, binding retries to the previously observed host and using the new verified generation. Effective catalog effects classify doctor repair/canary/live, dialog choose and framework settings values as writes; they never enter read recovery. Cancellation drops the connection and pending backoff. Writes never reconnect automatically after submission; partial request delivery and missing replies retain unknown-outcome inspection data. Reply IDs must match the request.

One service per canonical home and owner UID. Resolve canonical home once, reject unsafe symlink/ownership substitutions in private run/state paths and retain directory/file identities where needed. `run/owner.lock` is stable and is never unlinked/replaced while users may hold it. Service takes exclusive OS file lock before opening writable DB, socket cleanup or reconciliation. A second process fails cleanly without deleting a live socket. Stale socket cleanup only after obtaining lock and verifying socket ownership/type. `service status` does not signal a saved PID; liveness is lock + handshake/generation evidence. Avoid arbitrary /tmp fallbacks; use deterministic owner-only short socket directory with install tracking when Unix path limits require it.

Startup order: validate home/selector/schema → exclusive lock → SQLite recovery/identity load → restore operation fences and launch roots → bounded runtime reconciliation → bind socket → ready. Mutations requiring unreconciled units return not-ready; no opportunistic writes by CLI. `help`, `version`, discovery, schema and offline doctor work without service. Normal reads return `service_unavailable` when needed. Initialization installs/starts only through existing tracked platform lifecycle. Foreground mode installs nothing; `AIRSHIP_TEST_NO_SERVICES=1` refuses every native service-manager mutation even under temp HOME.

Explicit local `service ensure --operator` requires verified external ancestry, including saved launch/helper roots. A healthy verified handshake returns without a manager action. Otherwise recovery requires an existing installation with scheduler enabled and one unchanged owned service definition. It verifies home/database ownership, the exclusive writer lock and the registered manager's loaded path/UID/definition. A held writer lock or an active matching manager job is allowed to finish startup; neither is restarted. An inactive job starts through its supported manager; an unloaded recorded definition may be registered first. The writer lock is released before manager startup so the service can acquire its normal single-writer fence. Recovery never publishes a new installation, changes disabled scheduler preference, stops tmux or retries any unit operation. It waits up to fifteen seconds for a matching host hello after bounded manager actions. Test mode refuses native manager calls before effects; injected managers exercise recovery. `service status` reports lock-held startup as `running:true,ready:false` with connecting/failed state and the connection diagnostic, rather than claiming that the owner stopped.

Tmux rehosting persists the desired definition and an ordered action journal before manager
changes. A running server defers retirement and activation. On its next start, both explicit
`server ensure` and implicit unit launch reconcile the journal: inspect the loaded service in
the owning user domain, retire recorded tmux registrations, publish the owned replacement,
remove unchanged retired definitions, register the replacement and start it. File retirement
has its own committed intent and compares the owned digest before unlinking; ownership records,
action completion and its event commit together. Publication uses the existing file-intent
recovery path. Definition
publication is deferred alongside retirement so a replacement cannot invalidate the old
registration's ownership proof. Setup reports deferred paths separately from written paths.
Each manager action has a committed intent and a verified completion. Reconciliation advances
an interrupted intent only when inspection proves its postcondition; inconclusive effects stay
pending and are never replayed automatically. Manager output and process ancestry bind reported
hosting ownership to the expected loaded path, user domain and live tmux process. Tests inject
manager observations and effects; native manager inspection and mutation both refuse test mode.

Shutdown: stop admission; commit accepted intents; cancel only pre-effect cancellable work; stop observers; wait at most 10 s for tracked jobs to reach persisted safe boundaries; unresolved external effects become/recover as unknown, not failed. The periodic producer exits before the tracked-job set is locked for draining, so its final submissions can finish without blocking shutdown. Flush DB/checkpoint opportunistically, close channels and release lock. Never kill tmux units for service shutdown/restart. Before spawn, persist immutable launch ID intent. The atomic tmux birth stamp and reconciliation procedure below own the spawn proof; an inconclusive spawn never triggers a fresh launch. Units are never children of the host service: the independent tmux server owns them. Service-manager definitions must preserve tmux/units across stop, restart and upgrade, including group cleanup behavior; injected-manager tests verify this. Short-lived helper cancellation signals only verified owned process trees after their bounded deadline. An unreadable transcript during an idle policy apply leaves the process and pending change intact. A supervisor eventually has independent process lifetime; the service/runtime parity slices use existing tmux process ownership. Bounded blocking pool handles filesystem/process/Git work; dedicated writer thread handles SQLite; no blocking subprocess/SQL on Tokio executor. No thread per client. Pending jobs survive restart by persisted phases; an in-memory task handle is not authoritative.

### Large command text and oversized snapshots

Each public text value, including send/file/stdin text, prompts, ask fields and move/restart notes,
has an intentional new ceiling of 16 MiB UTF-8 bytes. Existing smaller semantic limits (such as
ask's character limits) still apply. Above 16 MiB return refused content_too_large before operation
acceptance or native input. Values larger than 512 KiB use a hashed chunked content blob on the
bulk channel; chunks fit the 1 MiB frame limit. The canonical request contains typed blob reference,
length and SHA-256, not a second copy of the body. Validate UTF-8 and byte count/hash over the
retained bytes; bound staging to the public limit, verify on host before accepting referenced
input, and submit once through the existing claim/ready/unknown-delivery contract. Never put text
bodies in events or log/argv. Unreferenced staging is private and reclaimable. Dry-run streams
validation/hash without persistent content, operation intent, uploads or native input.

Private bulk records begin with a bounded JSON template and typed references containing a
JSON pointer, byte length and lowercase SHA-256. Text bodies use UTF-8 bytes; aggregate JSON
bodies retain strict duplicate-key and depth validation. Ordered 128 KiB binary chunks carry
the content hash and exact byte offset, encoded as lowercase hex inside ordinary bounded
frames. An explicit end completes the record. Missing, repeated, reordered, corrupt or
interleaved parts close the transfer before dispatch. Small records retain their existing
encoding. Each materialized record retains at most 16 MiB of bulk content, with a separate
32 MiB process-wide retained-content budget and two active bulk transfers; control admission
continues to use its own existing byte budget. A delegated request retains its byte charge
through dispatch. Canonical delegated hashes replace large bodies with their content references.

Upload uses a separate authenticated request and readiness reply before streaming the same
hashed chunks. A local request binds the destination, generation and request key; a forwarded
request binds the archive digest to its existing delegated channel, sequence and request hash.
Archive bytes are bounded at 512 MiB and spool into owner-only, immediately unlinked scratch
files rather than service memory. At most two upload jobs stage or forward at once, one per
destination. Validate the complete archive and paths before operation acceptance; commit the
publication intent and emit Accepted before creating the upload directory. Interrupted intents
remain unknown and never extract automatically on recovery. Dry-run validates without a
publication intent or retained upload. Extraction accepts regular files/directories and bounded
per-entry PAX or GNU long-name metadata, rejects links, devices, traversal, duplicate entries
and sparse extensions, and removes only its own newly created directory on extraction failure.

Snapshot materialization remains bounded at 16 MiB globally. An oversized attempt yields one
resync_required without a partial usable host frame. After three consecutive oversized resyncs,
the CLI ends with not_ready/store_busy and remedy `airship status --brief`; successful complete
snapshot resets that count. Oversized control frame is rejected before allocation; a slow/oversize
subscriber cannot delay healthy clients. No infinite snapshot retry loop.

### tmux launch handshake and process-manager lifetime

Persist launch_id in intent before starting the tmux client and then persist that client's PID
plus native start identity. The unit session name remains the existing deterministic unit name.
Creation is one invocation: `tmux new-session -d -s <name> -e AIRSHIP_LAUNCH=<launch_id> ...`
with the explicit managed socket. AIRSHIP_LAUNCH exists from pane birth, avoiding any creation-to-
stamp gap. Read `show-environment -t <name> AIRSHIP_LAUNCH` and verify pane_pid/start identity for
the receipt; mirror verified launch ID to @airship_launch for the recoverable pane index.
Released-launch reconciliation may batch session-environment receipt reads, but every fast-path
match requires that authoritative receipt as well as pane tags and exact process identity.
Unreadable terminal or process evidence retains the current launch and publishes an idempotent
diagnostic that fences readiness and every input effect. It is not proof of process exit or
identity contradiction, including for adopted panes. A released launch never rewrites pane tags
to establish recovery. Exact current receipt, pane and native process identity can restore an
older `launch_unknown` row through one writer transition fenced by unit, launch, revision and
operation; a concurrent Stop wins. Repeated unchanged probes emit no events or state writes.
Live diagnostics bypass the periodic delay and stable-audit shortcut until recovery verifies
the launch and clears the diagnostic through that writer transition.
Recovery preserves native session identity, pending messages and unknown attempts; it cannot
replay an attempted input. Missing adopted panes may close only after a successful pane read.
Periodic launch reconciliation queues fairly behind observation work on the lifecycle gate, so
a continuously dirty observer cannot starve receipt validation or launch-authority revocation.
Periodic delivery selects only units with pending queue messages, unanswered delivery receipts
or answered decisions awaiting delivery before reading terminal evidence. No-op delivery requests
leave subscriptions intact; committed delivery events publish through the retained event queue.
Admission collects launch roots, retained descendants and current live runner-step roots in one
writer request, preserving launch and lifecycle fences without per-unit writer round trips.
Status reuses host display metrics for at most thirty seconds, keyed by the canonical service
home with one retained sample. Unit capacity and policy are read fresh; placement preflight and
admission continue to collect current host metrics rather than using this display cache.

Recovery first searches by session name/launch ID. If found and process evidence matches,
record receipt; mismatching launch ID fences visible launch_unknown for explicit restart/operator
inspection, never silent adoption or termination. launch_unknown is a durable launch-phase value,
projected as public unit activity unknown with a visible diagnostic and restart remedy, not an
unregistered global error code. Spawn deadline is 10 s, not proof of nonexecution.
Retry an unconfirmed spawn only with the same launch ID and deterministic session name: tmux's
name uniqueness rejects a delayed duplicate. A new launch ID is allowed only when the server
reports no session name and no pane carrying the ID, the recorded tmux client is verified dead
(absent or different start identity), and a further reconcile pass still finds no session. Only
that complete proof permits NotAttempted. A missing tmux-client identity receipt is not proof
of client death and keeps a new launch ID fenced. Otherwise retain launch_unknown; never blind respawn.
NotAttempted discards a newly allocated runtime session ID while retaining any explicit resume
session from the launch specification, so recovery cannot resume a session that was never created.
`airship restart <unit>` remains an authorized explicit recovery action, subject to these same
process/session proofs; it cannot bypass ambiguity by replacing the native session.

Unit launch shells open the private FIFO for read/write and wait at most 30 seconds for the
matching launch token. Expiry exits the pane without starting the runtime. A bounded service
pass runs every 250 milliseconds, serialized with lifecycle jobs; it reconciles starting and
unknown launches while the service remains running. A matching late birth is registered and
released under its original generation. An uncertain spawn is never dispatched again.
Stable live and stopped units without unfinished jobs are audited at most five seconds apart;
new lifecycle work bypasses that interval. Admission still verifies current process and launch
identity before effects, independently of the periodic audit.
Stable audit eligibility is cached only at an unchanged writer revision, with matching revisions
before and after reading unit, adoption and runner state in one writer turn. Every audit still
reads all native panes and authoritative birth receipts together, verifies PID/start identities,
checks active
move ownership and refreshes authority roots. Changed or incomplete evidence runs full launch
reconciliation under the same lifecycle gate and five-second deadline.
The native tmux audit collects pane fields and authoritative session-environment receipts in
one invocation. Its immutable pane snapshot also serves fallback observation on the same socket;
sharing retains the original snapshot time and never extends the next fallback deadline.
The audit also proves that those units use the native default socket rather than adopted
sessions. Observation may reuse that stored binding proof only at the same completed writer
revision and socket; request handling or a revision change restores the normal adoption read.
Stored authority roots may be reused only at an unchanged writer revision, checked before
and after loading the roots. Native caller ancestry and PID/start identity are revalidated
independently on every admission; cached storage rows never substitute for that native proof.
Audit and fallback identity checks read fresh boot/PID/start/UID and parent/group metadata
without fetching executable paths that those checks do not consume. Caller and boundary
inspection represent unreadable executable paths explicitly as unavailable. Mutable executable
strings, including the first macOS KERN_PROCARGS2 string and argv, never establish executable
evidence or runtime classification. Exact boot/PID/start/UID, parent and group metadata must
agree around path inspection; exited or changed processes remain unverifiable.
An unavailable executable may retain caller authority only at an exactly matching active recorded
root, with full native ancestry to that root and onward to PID 1. Every other same-account ancestor
still requires executable evidence; retained descendants alone do not grant this exception.
Unreadable SSH ancestry remains refused, including SSH command records at a recorded root.
Missing outside-account boundary evidence remains incomplete under the native platform contract.
Root, pane, launch, conversation revision and receipt fences remain unchanged; replacement never
creates another process or session. External callers with unavailable ancestry fail closed with
a specific diagnostic. Linux retains kernel deleted-executable evidence and suffix-aware system
SSH matching. Recorded launch ownership compares process identity, not a filesystem pathname.
On macOS, runtime file discovery reads bounded native vnode descriptors through the safe process
inspection binding. Both descriptor reads and path metadata must agree on device and inode;
process start identity remains verified before and after discovery. No polling helper is spawned.

Stop repeats bounded process enumeration and signalling until a complete pass finds no live
member, including descendants discovered after earlier signals, the recorded session and its
process groups. Observed identities and group/session membership commit in SQLite before
signals, so recovery retains detached members and earlier groups. Two consecutive empty passes
confirm absence. Dead panes require the same proof before stopped, close or replacement. The bound is 256 passes and the grace period plus two seconds; failure retains the reservation and
returns an unconfirmed outcome. Linux opens a pidfd, checks native identity while the fdinfo PID
still identifies that handle, then signals only through pidfd_send_signal. macOS signals only
recorded owned process groups, checking live leader identity and member group/session immediately
before each signal. macOS has no stable signal handle: leader exit and group-ID reuse between
the last inspection and killpg remain a residual kernel-interface race. A dead or changed leader
never authorizes a numeric-PID fallback; survivors without a verified live leader remain fenced.

An exited process, including a kernel-confirmed zombie on macOS, is already stopped. ESRCH
alone does not prove that an unreadable process is dead: native absence or zombie status must
be verified, and surviving descendants still require the complete tree proof. Stop ownership
keeps launch, pane and process identity fencing while allowing the recorded root to have exited
before or during teardown. Explicit stop, close and restart retries admit existing launch_unknown
rows under the same unit/move gate, retain their reservations and recorded stop evidence, and
release capacity only after the required death proof. Stop diagnostics retain the underlying
termination error rather than describing a wrapped process error as a storage I/O failure.
A close with no recorded process root first consumes durable launch-absence proof. Proven
unattempted launches can finish explicit stop/close jobs with history and confirmed operation
outcomes; proving that no runtime launched does not fail the requested lifecycle operation.

Changing a launch to unknown, stopped or closed revokes its active root in the same serialized
storage/live-root transition. Historical process identities remain restrictive provenance. Every
caller admission rebuilds active root bindings from the unit's current launch generation and
phase; inactive roots classify matching ancestry as unverified rather than external. A receipt
can restore authority only after matching launch, pane and native process evidence.

Host-service launchd definitions set AbandonProcessGroup=true; systemd definitions set
KillMode=process. The tmux server is never a service child and remains independently hosted.
Injected-manager stop/restart/upgrade tests must prove unit, runner, pane/process start identity,
native session and authentication bootstrap survive while owned short-lived helpers drain.

### Native host upgrades

An enrolled controller delegates upgrade preparation and completion through a separately typed
`_host apply` body bound to the worker's configured controller and authenticated destination.
The local controller prepares the same writer operation and returns a private handoff to its
verified invoking CLI. An invocation originating on a worker executes the controller's already
staged helper through its configured SSH route and completes through authenticated controller
forwarding. Workers complete sequentially before that controller handoff.
Preparation preserves active move records and checks every unfinished or unknown operation, verifies the
unchanged owned host-service definition executes the stable home binary with unit-preserving
manager semantics, and commits the artifact digest, previous digest, home, database generation,
manager definition and a one-use helper token hash before staging or manager effects. The token
is a narrowly scoped capability for that accepted upgrade job, never caller or general operator
proof. It travels only in the private response or helper stdin, never argv, events or saved public
results. The private `_host-upgrade-owner` executable mode accepts that saved permit on stdin
and an optional `--rollback` selector, with no general privileged command dispatch. An unverified
SSH invocation cannot prepare an upgrade.

Upgrade maintenance stops new mutations and periodic effects and is restored from the saved
operation before startup reconciliation. Only authenticated completion and the original local
CLI continuation may pass the upgrade maintenance gate. A bounded helper runs independently of
the service, validates the saved capability and exact plan, retained SHA-256 and native version
report, stops only the tracked host service through its manager, acquires the ordinary lifetime
owner lock, and rechecks generation, operation phase and blockers before swapping. It retains
an adjacent previous binary, commits each phase and event together, fsyncs the replacement and
directory, and publishes by atomic rename. Neither manager action targets tmux or units.

The restarted service must own the same home/database generation and answer a compatible fresh
private handshake. Remote completion additionally requires a fresh enrolled authenticated
request. Different native release strings are allowed under the public version-skew contract;
legacy/Python responses and schema-major changes are refused. Failed verification or activation
restores the retained previous bytes under the owner lock and restarts the previous service.
Completion records success or a confirmed rollback only after the corresponding installed digest
and service readiness are established. Interrupted or inconclusive effects remain unknown and
fenced for explicit operation inspection; they never replay automatically. Upgrade does not
rotate database generation or peer identity and never authorizes an offline legacy cutover.

## 6. SQLite authority, transactions and streams

`state/control.sqlite3` on supported local filesystem; no network/shared mount. WAL, `synchronous=FULL`, `foreign_keys=ON`, `busy_timeout=250ms`, `trusted_schema=OFF`, no loadable extensions. On macOS set `fullfsync=ON`; supported durable VFS/fsync behavior is a release test. Never acknowledge a failed/ambiguous commit as success. One writable Connection on one dedicated thread; at most two read-only connections on bounded blocking contexts. Foreign callers never open mutable DB directly. Offline importer/repair takes the lifetime ownership lock too.

Initial schema:

- `meta`: schema version, immutable host identity, random database generation, migration epoch, clock_floor, oldest retained sequence and Rust acceptance marker.
- `decisions`: existing decision identity/status/asker/question/recommendation/options/answer fields, revision and timestamps; unchanged verbatim text semantics.
- `operations`: request key unique across host generation, principal key, normalized typed payload hash, canonical payload or private payload reference, kind, phase, outcome, revision, stored public result, timestamps, deadline and policy revision.
- `events`: sequence `INTEGER PRIMARY KEY AUTOINCREMENT`, transaction ID, type, entity ID/revision, visibility class, bounded redacted payload and timestamp.

Service startup and offline migration use the same ordered schema bootstrap. Base metadata,
operations and events precede domain tables; unit records precede move leases, observations,
sessions and delivery consumers. Metadata has exactly one row keyed by `singleton=1`.
Read-only admission and dry runs preserve database and WAL bytes, tracked files and permissions.
SQLite may refresh the existing `-shm` WAL-index cache while opening a read-only connection;
that coordination cache is not authoritative state.
Prepare database and sidecar permissions before opening SQLite. Never reopen and close a raw
descriptor for these files while SQLite connections are live, because closing it can release
the process's SQLite record locks. New WAL and shared-memory files inherit the private database mode.

Framework jobs persist intent, native root, scope, policy revision, deadline and terminal phase.
Before writer startup, identity reads hold a shared home-directory lock when no writer owns
the home. A missing or empty WAL then permits an immutable read without creating shared-memory
files. A nonempty WAL always uses ordinary read-only WAL access; missing shared-memory evidence
fails closed rather than ignoring uncheckpointed launch or helper roots. A running writer keeps
the existing read-only WAL path. Identity inspection never migrates schema or advances the clock.

Framework state/cache is keyed by framework identity, hook and hook ID. Job completion, root
revocation, successful state/cache update or failure marker, bounded redacted logs and framework
event commit in one transaction. Failure preserves the last successful state/cache timestamp.
Tick failure notification eligibility is persisted at most once per hook/check per 24 hours.
Recovery marks unfinished helper jobs unknown and revokes them; it never releases or replays
an uncertain hook. Resolver jobs use the originating request key so retry cannot rerun a hook
whose completion preceded interrupted unit admission. Resolver start dry runs that would need executable resolution refuse before helper intent;
static role dry runs retain read-only validation. Helper-job admission is bounded to four
active jobs and 10,000 retained jobs; capacity refusal preserves existing records.

Service hook logs and diagnostic tails remove control characters, replace the Airship home,
bound each line, and redact lines containing credential, token, secret, password, authorization,
bearer, API-key or private-key markers. Event payloads contain only job identifiers and phases.
Policy revision is read at admission and checked in helper bind/completion and command admission
transactions; a stale policy cannot publish successful hook state or release new unit work.

Add actual-consumer tables in later slices: units/launches/observations, outbox, delivery attempts/claims, move source/destination/reservations/jobs, history, framework state, install bookkeeping, notification dedupe. Unit/decision/move primary records are ordinary relational state; event log is a recovery/feed journal, not the source from which every state row must be rebuilt. JSON columns are limited to genuinely variable contract objects; do not store the entire old filesystem as opaque DB blobs.

A short `BEGIN IMMEDIATE` transaction checks selector/schema epoch, authorization policy revision, request dedupe and entity revisions; changes domain state, operation result and event row(s); commits; only then publishes/acknowledges. No runtime/Git/file/SSH calls inside it. No-op retries return stored result without duplicate event. A read projection cannot change authoritative state; app-seen/receipt observations enqueue explicit service transitions instead of hidden file writes. `publish` failure after commit leaves durable rows for replay; it does not undo state or repeat side effects. Startup/reconnect can re-read them.

Files referenced by committed state are written temp → file fsync → rename → directory fsync first, then DB reference commits. Crash leaves an orphan, never a DB pointer to unstaged bytes. External mutable config edits are validated and imported as a service transition with digest/revision; invalid edits keep last valid applied config with visible diagnostics. Service-managed config edits use durable file intents and reconciliation; SQLite plus filesystem is not falsely described as one atomic transaction. Credentials are never in config/event records. Native transcripts remain native files; derived indexes are disposable.

Cursor is `(generation, sequence)` scoped to host and authorized view. Sequence never resets within a generation. Restore/reimport/rebuild rotates generation. No comparison across hosts. Snapshot watermark W and all snapshot rows come from one SQLite read transaction.

Status snapshots include active unit rows and their launch/session-fenced cached observations,
queues, session controls and pending settings in the pinned read transaction. The service uses the
same public unit projection and decorations as ls, includes at most twenty history records, and
sends a complete host object before SnapshotEnd. The watch client publishes that object unchanged. Each database reader may retain one bounded
unit view while its SQLite data version is unchanged across snapshot pinning. A version change
invalidates that view; decision filtering and subscriber registration still use the pinned transaction.
Unchanged subscriptions share immutable private unit rows and their exact serialized byte count.
Each subscriber retains its full byte charge; public decorations are rebuilt without cloning
private launch specifications or repeating unchanged byte-count serialization.
The watch client serializes each complete public frame into one bounded output buffer and
writes the JSONL record together, matching ordinary status output rather than issuing many
small writes while serializing.
Committed unit and observation events wake existing subscribers without replacing their snapshot.
Host objects exceeding 256 KiB fail explicitly with store_busy and the status --brief remedy.
Status receipt checks read only units with unconfirmed delivery attempts.
The read-deadline watchdog sleeps while no read guard is active. Bounded, coalesced start and
finish signals wake it to wait for the earliest active deadline; expired guards retry interrupts
every five milliseconds until the read ends. Idle readers do not run a polling timer.

Race-free snapshot algorithm: writer processes `SnapshotAndSubscribe` between commits; dedicated reader establishes its read snapshot and reads W while writer briefly waits; writer registers subscriber for all committed events `seq>W` before allowing the next commit. Reader materializes bounded snapshot from that pinned transaction, releases it within 5 s, streams SnapshotBegin/chunks/End, then drains queued events greater than W in order. Commits and subscriber registration share the writer's ordering; commit-before-registration/publication races cannot skip an event. On snapshot timeout/queue overflow emit resync or close; never pretend the snapshot is usable.

Replay algorithm: in the same barrier register live delivery for `seq>H`, read high watermark H and retained lower bound, pin read transaction, and replay `(cursor,H]`; live queue contains only `>H`. Stream replay, CaughtUp(H), then queued live records. Both paths deduplicate cursors; filtered hidden events advance a checkpoint cursor without leaking payload, so a visibility gap is not interpreted as data loss. Authorization view change forces fresh snapshot. Cursor from another generation, ahead of current head or below retention bound yields resync. Limit one replay/snapshot per connection at once; expire stalled read snapshots after 5 s.

Use bounded subscriber mpsc queues, not an unbounded broadcast history. Serialize once per equivalent visibility view, share immutable bytes, charge retained bytes per subscriber and globally. Overflow disconnects/resyncs only that subscriber, with no producer await. Persisted log handles retry; a dropped notification is never treated as successful delivery. Periodic checkpoint uses PASSIVE on writer every 30 s or 4 MiB WAL growth, never waits for slow readers. Cap live read transactions; WAL above 32 MiB triggers snapshot cancellation/checkpoint pressure, and above 64 MiB stops new writes with `store_busy` until safe checkpoint rather than unbounded growth. Preserve durable DB state, never delete WAL to recover space.

Events retain at most 100,000 rows, 64 MiB total serialized payload, or 7 days, whichever bound is reached first; prune in 1,000-row transactions and persist earliest cursor. This is control feed retention, not permission to delete decisions/history/unknown operations. Event rows contain identifiers, revisions, statuses and bounded sanitized summaries, not prompt bodies/answers, credentials, full transcripts or attachment bytes. Decision detail is obtained through authorized state reads. Terminal bytes are transient on a separate future protocol with offset/snapshot recovery, never control events.

## 7. Idempotency, external effects and move invariants

Canonical request hash is SHA-256 over versioned serialization of normalized typed command/options/target IDs/expected revisions/content digests; client display hints and transport request IDs are excluded, authorization-relevant data included. Serialize struct fields deterministically, sort map keys and preserve user text/argv bytes. Bound secret input uses a private in-memory input channel; do not persist credentials in canonical request. Credential changes require command-specific handling in their owning slice, never hash/log raw keys into public events.

Request keys contain 128 random bits plus client issue time in Unix seconds. Every request
also carries the database generation advertised by Hello. Generation mismatch refuses with
idempotency_conflict, details.reason=generation, before effects. Within that generation, reuse
with different principal/payload is idempotency_conflict; same identity/payload returns or follows
the stored operation, never repeats an uncertain effect. A fresh channel sequence permits a
logical retry under the same request identity; a new CLI invocation does not auto-retry unknown
input with a fresh key.

Each write transaction maintains meta.clock_floor as the highest service wall-clock reading ever
committed; never lower it or advance it from client times. Effective now is max(service wall
clock, clock_floor). Reject keys older than 24 h or more than 5 min in the future relative to
effective now using idempotency_conflict with details.reason=key_expired. All result compaction
and tombstone pruning use effective now too, so clock rollback cannot revalidate a pruned key.
More than 5 min wall-clock lag behind clock_floor is logged and surfaced by doctor. An expired
key may return an already-stored outcome without effects, but a pruned/expired key never executes.

Keep full terminal results 7 days, then compact to key/principal/payload/outcome tombstones until
8 days; afterward prune only resolved terminal rows. Unknown/unresolved operations never prune.
Hard cap is 200,000 operation rows per generation, with 10% recovery capacity reserved; new
ordinary mutations stop at 180,000 rows with store_busy and an inspection/recovery remedy rather
than evicting evidence. Lookup/cancel/recovery use reserved admission and remain available at
capacity; new rows cannot exceed the hard cap. The separate 1,024 nonterminal admission limit
still applies. Clock rollback/restart tests must cover expiry and tombstone pruning together.

Unit admission first looks up the request key, principal and canonical typed payload before
resolving mutable files, configuration or adapters. Before executable role resolution or helper
job creation, enforce caller read-only restrictions, host role acceptance, host permission ceiling,
reserved-answer prompt checks and requested capability rules. Resolver-dependent fields still
require validation after resolution. Retain the verified policy revision through resolution and
rebuild Begin authorization at that revision after caller revalidation; compare it again inside
the admission transaction. A policy change during resolution refuses before a unit effect.
Begin persists the resolved launch input and
a concrete lifecycle job atomically with the operation and event. Its accepted phase permits no
effect. After writing Accepted to the client connection, the service commits ready, then runs
the job independently of that connection. Recovery resumes ready/prepared jobs, re-verifies
stopping jobs, and reconciles dispatching jobs without repeating spawn. Replacement and job-phase
advance commit together; completion records the stored result and finished phase together.
An accepted job whose acceptance write was interrupted remains inert until the same request is
retried and Accepted is sent. Client disconnect after ready does not cancel accepted work.

Before scheduling any external effect, emit Accepted{operation_id}. CLI reports the ID on stderr
as text and includes details.operation_id and details.inspect=`airship operation show <id>` in
every subsequent non-success envelope. This is inspection information, never authority. If the
CLI disappears before saving it, operation ls discovers accepted work without reissuing input.

Operation show/ls authorization: verified external with --operator may inspect any operation on
that host; a verified managed unit may inspect its immutable unit ID across launches; verified
external without --operator may inspect external-principal operations on that host, never unit
results. Callback Helpers have only the read operations in §3's exhaustive table and cannot
use operation inspection to expand scope. Destination enforces the same authenticated origin
principal/flag rules. Operation ID/listing never grants mutation, resume, cancel or input rights.
Operation ls filters by state unknown|running|all (default unknown); --unit NAME only narrows the
authorized set and never grants access. Existing recovery commands require their normal authority
and effect fences; there is no generic bearer resume capability.

Dry-run validates policy, values, local attachment inputs and readiness without an operation row, event, upload, reservation or external effect. Queue edits use revision CAS; a stale editor returns existing `queue_changed`. Fan-out retains successful and answered-failure data with existing partial semantics.

Remote Send admits only destination attachment descriptors. Origin routing refuses local path flags
before forwarding or fan-out, and delegated delivery independently refuses them before reading any
path or accepting an operation. This includes dry runs and older peers. The registered
`attachment_upload_failed` error retains a draft-preservation hint. Explicit uploads remain separate;
caller-provided absolute paths are never evidence of origin bytes or destination ownership.
Upload consumes verified mutation admission once before receiving content. Later receipt and
publication stages revalidate the same caller, channel authority, roots and restrictions without
consuming a second admission. A publication claim atomically compares the captured operation policy
with the current policy and is one-use. Revoked authority or changed policy refuses before files
are published; an accepted uncertain upload is never automatically replayed.

Before external input: service obtains per-unit claim tied to unit revision, launch/session identity, move epoch and operation; rechecks ready gate/dialog fingerprint/current process identity; validates attachments into private snapshots; commits attempt intent including exact text identity and receipt baseline. Then it performs one native send/submit. A crash after intent but before observed receipt is conservatively `DeliveryUnknown`, even if it may have happened before the syscall. Only adapter proof of NotAttempted permits returning to pending. Cancel/client EOF/deadline/service restart are not NotAttempted proof.

A live queue-input worker keeps the public row `delivering` through paste/render/submit and the
existing five-second native receipt observation window after submit. An authentic receipt within
that window changes it directly to `delivered`. Expiry or a proven terminal attribution failure
publishes `delivery_unknown` with its reason; late authenticated receipts may still settle an open
receipt window. The durable input attempt and uncertain effect outcome already fence replay during
this wait. Close and Move still see unresolved delivery. The grace is never restored at startup:
an interrupted attempted row becomes unknown, while a reserved row with no paste intent retains
the existing known-no-effect recovery. Draft and hook-context delivery keep their own contracts.

Receipt is a complete native user input or supported adapter submit evidence bound to the saved attempt, original unit/launch/conversation revision/session, transcript file identity/offset and native timestamp rules. Native attempts persist their comparison rule; legacy and hook-context attempts remain exact. New `native_whitespace_v1` attempts compare the adapter's whole-message body after removing Unicode whitespace, with every other character exact. Only the versioned native wrapper grammar can alter that body. Raw evidence and original queue/paste bytes remain unchanged. Whitespace-only semantic changes are an accepted residual, including code indentation and word spacing. A substring, assistant message, newer launch, arbitrary prompt hook or identical older message is not confirmation. Preserve current ten-second answer observation grace and late reconciliation; no repeated keys/input to seek confirmation. Hook-returned answer context is also an external effect. Commit an attempt intent before native stdout. CLI death, partial write or disconnect after intent leaves DeliveryUnknown; it cannot be delivered again by a hook or terminal automatically. A completed stdout write alone is not proof of native receipt. This intentionally tightens the legacy at-most-once loss window. `decisions resolve --operator` closes uncertainty without sending and never claims delivery. Queue unknown rows stay fenced; answers have priority, then FIFO outbox; preserve current 20-row outbox and 200 attachment receipt bounds. Draft paste, dialog keys and interrupt get their own attempt proof; repeat RPC acceptance is not repeat terminal input.

An adapter-classified clear is a conversation control, not a user-message receipt. Before binding its authenticated next session, the service reads the original source from the saved attempt offset with the bounded receipt reader. A complete empty user-input window is sealed to that exact next session; intervening input, partial/unreadable evidence or a superseding notification closes attribution without confirming the control. Native user-submit notifications always close a clear owner, including the first notification after Enter. Service clear input requires an authenticated original transcript before admission; ordinary first messages retain their transcript-independent readiness. Its original queue row settles atomically with an authenticated same-owned-launch clear boundary only when the original conversation revision, native session, pane/root, durable submit intent and active attribution owner still match. It retains its message/operation IDs and original session/revision, omits `native_event_id`, and exposes `control_receipt` containing `kind="clear"`, the authenticated next `session_id` and next `conversation_revision`. No transcript event is synthesized. A native user event, superseding effect, closed attribution window or unsubmitted attempt cannot settle as clear; unrelated pending/unknown rows remain attached to their original conversation. A lost boundary remains unknown and never replays. Unsupported adapter conversation-change commands are refused before Send admission and again before draining old queued work; their text is never pasted.


A separate durable receipt owner fences broader native comparison independently of the input-effect
token. A distinct durable submit intent is fenced once after the final render/process checks and
immediately before the Enter effect. Paste intent alone cannot confirm a native input. A known
failure before this boundary closes attribution; a crash before it leaves an unsubmitted attempt
that cannot claim later manual input. A crash or syscall failure after submit intent remains
uncertain and may be reconciled from authentic native evidence, without another Enter. The original
native submit callback marks that owner once only after submit intent; an earlier callback closes
it without restoring the input-effect token. A later callback, input intent
(including exact hook context or draft placement) or control intent closes it. The first eligible
complete native input either confirms or closes the window; a later matching input cannot replace
an earlier mismatch. One native event can settle only one attempt. Existing confirmed queue and
attachment receipts backfill event consumption without changing legacy text rules. Same-generation
first binding extends only its saved attempt, and restart retains the owner and closed diagnostics.

Receipt readers expose incomplete, invalid, unsupported, oversized, exhausted and unavailable
sources explicitly under the runtime bounds. An authenticated unrepresentable input is a barrier,
including multi-block users; it is never equivalent to absence. Partial trailing records and IO
unavailability can recover through another read. Other barriers close attribution. Queue errors
retain `not_submitted` with the specific reason and closed-window detail; decision delivery hints
expose the same reason. Unchanged diagnostics emit no event. A later valid receipt clears a
transient diagnostic and settles the original operation without another terminal effect.

Startup trust key receipts can fence an absent session; the indexed session uses an empty
sentinel while the receipt retains null. A verified trust screen marks the receipt as startup
trust even when an authentic transcript is already present. This marker orders key confirmation
before queued input; it grants no first-input or session-binding permission. Until its Enter
closure is confirmed, automatic messages wait and a
native kickoff advances the turn token without replacing that key receipt. Generic dialog and
interrupt supersession remains unchanged. The writer captures the conversation revision at key
intent. An authenticated first transcript binding may associate the active startup trust key
with the newly discovered session, preserving its original absent-session fence. This association
requires the original launch, process, pane, unit revision, conversation revision, policy and
input token. Lookup then finds the same persisted receipt by the authentic session. Confirmation
accepts its original or associated session only while that conversation, process, pane and token
remain current. Replacement, clear, superseded keys and legacy unknown receipts receive no such
association. Navigation requires its observed target position; Enter and Escape require observed
closure. Session binding alone confirms neither. Service restart preserves the receipt; observing closure can confirm it without
another keypress. Closure polling refreshes the current unit before reading its observation,
retaining launch, pane, runtime and conversation revision fences across the first binding.
Each subsequent navigation key uses that refreshed observation's source and unit/session fence.
Authentic binding between navigation and Enter cannot reuse the original call's stale revision
or absent session; the same public dialog operation can finish without another operator choice.
Queued delivery waits fairly for the unit gate rather
than discarding a poll when an observer owns it. Observations and input controls capture the
current viewport, excluding scrollback; historical interrupt hints or dialogs cannot keep a
cleared screen busy or blocked. Supervisor capture accepts a `screen_only` option that defaults to false,
preserving ordinary bounded history capture.

A fresh owned runtime may expose a ready composer before creating its native conversation.
Process launch, input readiness, assigned identity, native transcript binding, durable message
acceptance, terminal attempt and native receipt are distinct facts. The service derives fresh
eligibility without a source from its original idle TUI launch job, excluding adoption, resume,
runner execution, initial prompts and any recorded input or native history. Authentic source
binding is distinct from native history: an empty or metadata-only source permits first input
only after a bounded, fully consumed observation proves no prior native history. Partial reads,
source loss and incomplete reconciliation cannot grant this eligibility to an adopted or resumed
conversation. A bound source always requires exact-session resume. An unused launch may explicitly
restart without native resume, preserving any assigned ID, only after the owned process stops
and bounded adapter discovery proves no native session file exists. Ambiguous or incomplete
discovery refuses. An uncertain input without an authentic ID cannot restart fresh. These boundaries
also cover missing cached IDs: any native file modified since launch with matching or unverifiable
workspace ownership blocks fresh restart, including input written while the service was offline.
Absence of cached input or session facts is insufficient. These boundaries
survive service restart. An assigned ID is an expectation, not transcript or delivery evidence.
New launches persist their fresh boundary. Legacy launches require their original start job and
retained launch-intent event; missing proof produces a visible diagnostic and preserves pending
input without attempting it. Source binding, native history and input consumption are separately
latched per launch and conversation revision before observation replacement. Transcript loss and
event retention cannot reopen a known conversation. An assigned but unbound ID cannot be passed
to native resume on restart.
Queue admission optionally compares the captured launch and conversation revision under the same writer transaction;
immutable unit IDs prevent name reuse from redirecting acceptance. Delivered rows retain the
verified native user event ID. Prompt hooks never synthesize an attempt proof from matching text.
Source-move lease admission atomically refuses unresolved delivery state; concurrent acceptance
cannot cross its fence. Stop and explicit Close retain the inspectable queue and unknown attempts.
Move-list rows retain the original immutable source `unit_id` from the move binding. Historical
retry targets that identity on the original source host; a reused display name is not ownership proof.
The same identity remains available as `src_record.binding.unit` in move inspection.

Initial native binding retains conversation revision zero. An authenticated same-launch clear
increments the revision atomically with binding. Accepted input retains its original revision;
the new revision receives distinct input, history and source facts. Prior native files and delivery
records remain intact, while current observation caches cannot import the previous conversation.
Old pending and unknown input never transfers to the replacement conversation. Legacy rows with
no revision remain unassigned after retained clear evidence, with a visible refusal. Native
attempts persist their conversation and policy revisions with the original session and source fences.
Before paste and Enter, the writer reloads the active unconfirmed attempt and validates the input
token, current conversation revision, policy, process root, launch, pane, socket and move lease.
Authentic first-source binding may update that attempt within the same conversation revision,
including between paste and Enter; general unit revision changes do not imply a new conversation.
Older unbound attempts cannot acquire a replacement source. Confirmation requires the captured
conversation revision; historical settlement requires separately retained original execution evidence.
Queue selection bypasses only known older revisions while preserving their rows and operations.
Current, future and unassigned unknown ownership fences delivery. Automatic handoff clear refuses before
input effects until it can preserve this boundary across its own control receipt and reinjection;
existing handoff and queue state remain available. Compact within a conversation is unchanged.

Explicit `send --queue` acknowledges durable acceptance with its original message and operation IDs,
pending status and queue revision after arming the recoverable delivery job. It does not wait for
native input, transcript creation or model output. The owned asynchronous job and periodic recovery
use the same input claim and receipt rules. Queue state and operation inspection report later
delivery or uncertainty; an accepted intent is never reported as a native receipt.

Adapters supply first-input evidence after bounded process/session discovery: an empty live
composer, no busy/startup discovery state or dialog, and no contradictory native identity or
open rollout. The service binds that evidence to the current owned launch, process and pane.
Transcript absence does not prevent first input. Trust, login, pickers, drafts, stale roots and
incomplete discovery close the gate. Both paste and submit revalidate the current viewport.
Source presence describes the current bounded discovery, not a historical latch. An unselected
partial source that disappears cannot permanently block the same still-unused fresh launch.
Authenticated source binding and native history remain durable facts: losing an authenticated
source refuses input, including an admitted first attempt, until that same conversation is readable.
An in-flight first attempt may retain its admitted unused-launch permission after consuming that
permission in storage. It cannot replace current source evidence with its admission snapshot:
new native history or invalid identity stops before Enter. Temporary inspection failure waits within
the same render deadline; after paste, a present but incomplete source also waits. Live-process inspection failures retain the
last published projection and reader progress while scheduling another bounded observation. A
per-launch inspection barrier prevents input from using that retained projection until fresh source
discovery succeeds. Failed inspections use the ordinary due-observation schedule so a persistent
failure cannot monopolize discovery continuation. Process loss and contradictory source evidence remain visible failures.
Inspection unavailability uses `runtime_observation_unavailable` with exit kind `not_ready`, independently of caller authentication.
Expected hook paths do not prove source
presence. Current authenticated busy, compaction and dialog evidence remains authoritative.
Each adapter extracts the entire current composer using its native marker and complete footer
boundary; footer-shaped input and embedded prompt markers cannot discard edits or select history.
The display check removes Unicode whitespace from both sides while preserving every other
character. Submitted bytes remain unchanged, including tabs, NBSP and multiline text. An empty
composer, exact expected-text prefix or busy runtime with matching text may wait within one
30-second render deadline shared by pre-paste inspection and submit checks. Every poll revalidates
the same attempt, launch, conversation, policy, pane, process and source. Recovery rechecks source
conflicts and history before input. Expiry before paste releases only a proven no-effect reservation;
expiry after paste retains an unknown outcome and cannot replay. A mismatching composer must remain identical across captures at least
300 ms apart before refusal; changing or transient frames cannot extend the deadline. Visual waits
release the service mutation gate, while paste and the final fresh capture/submit-intent/Enter
boundary retain it. Authenticated hooks and other units can therefore progress during the wait.
Ownership loss, terminal capture failures, manual supersession and dialogs stop immediately; mismatch or timeout
retains its specific diagnostic without Enter or replay. A
whitespace-only concurrent edit is an accepted display limitation and the versioned native receipt
rule also accepts whitespace-only differences. Non-whitespace mismatch remains unknown even if
Enter occurred. Screen evidence never confirms native delivery.
Transcripts remain an output/read model.
Draft-only input uses the same bounded placement check and ownership fences without Enter.
Verified placement atomically settles its attempt and draft operation; it has no native user
receipt and cannot later be relabeled as a submitted send. Same-conversation native source
binding may update a pending placement fence; changed conversation, token, policy or process
prevents confirmation. Failed or uncertain placement preserves the original draft and never replays.
Settled placement alone does not record native input. If the operator clears that composer without
submitting it, a later explicit send may use verified first-input readiness. Unsettled placement,
native submit hooks and authentic user events still consume that eligibility.
Late startup hooks preserve already-verified fresh native composer observations without copying
an expected file path into an authentic transcript field. The current screen and durable unused
boundary are rechecked; consumed input clears fresh readiness in the writer transaction. A hook
without native readiness evidence cannot publish idle merely from its startup state.
Incomplete startup and unused native launches retain observation attention. Unobserved live
launches and due attention are polled before retained-unit fallback, with bounded polling intervals; startup hooks request
native observation even when the composer has not yet been drawn.
Already-closed legacy queues remain readable by immutable source ID. History resume refuses
their unresolved input and never transfers or replays it into a new unit.
Cancelling an unattempted pending row also marks its original send operation cancelled with the
message ID and outcome. A lost cancellation reply remains recoverable through that operation;
queue omission alone is not proof. An attempted or unknown row cannot be cancelled or replayed.

Terminal delivery first reserves the original accepted row and operation, marking the row delivering
without consuming fresh-input eligibility or claiming an external effect. The writer commits a distinct
paste-request stage immediately before either native transport requests input; that stage consumes
fresh-input eligibility atomically. A refusal or service crash while still reserved records not-attempted
and returns the same row to pending with its specific gate reason. Edited text retains its original
operation identity. This recovery never resets observed input, native history or source binding and
cannot retry a persisted paste request. Missing legacy stages provide no no-effect proof.
An unversioned pending row may bind only to the unchanged initial conversation, in the same
transaction that reserves it. A previously reserved initial-conversation attempt can release its
unversioned row as not-attempted after worker refusal or service restart, retaining the accepted
message, operation and text. This release does not assign the row to a later conversation; the
normal gate still refuses ambiguous unversioned input after a conversation replacement.
Hook submissions and authentic native user observations also consume eligibility permanently. A crash after paste or Enter
leaves delivery unknown; no hook, tick, queued retry or service restart replays that attempt.
The attempt retains its expected ID, which may be absent, until authentic observation pins its
first transcript file identity to the same launch, process and pane. A preallocated ID must match
exactly. Only an exact new native user event confirms delivery.
Text comparison rules never grant effect attribution. Every receipt requires the attempt's active
single-owner window and first eligible native user event. Terminal and tick attempts require a
persisted submit intent; a hook's persisted return intent is its effect boundary. Superseding input,
control or effect closes either window. Legacy unknown attempts without this evidence remain unknown
without synthesized stages, owner backfill or replay; already-confirmed legacy receipts remain intact. No session, transcript file,
completed observation or reply is synthesized. Established and resumed sessions require their
exact native transcript and retain their ordinary readiness and receipt fences.

Acceptance means durable intent, not external completion. Accepted operation survives disconnect. `operation show <operation_id> [--operator]` and `operation ls [--state unknown|running|all] [--unit NAME] [--operator]` are principal-scoped agent-safe reads of the stored operation phase/outcome/result; they never resume input. The operation ID is the inspection reference in unknown-outcome details. Reply means stored public result; a final success follows existing command completion semantics. Read timeout is harmless. Mutation timeout/disconnect after acceptance gives operation_outcome_unknown plus operation_id and the exact inspection command; operation ls is the scoped discovery route if that ID was lost. Cancel before effect is durable Cancelled; cancel during/after effect returns current phase/unknown and may request future cooperative stop, never rolls back reality. Authorization policy is rechecked immediately before a new privileged effect; revocation prevents not-yet-attempted effects but does not erase accepted outcomes.

Moves retain current source/destination state machines and exact thirteen phases. Driver is a durable service job; source/destination records authoritative, driver progress derived. Each host step uses `(move_id, role, phase, phase_epoch)` as idempotency key and CAS revision, checks active driver generation, target launch and placement reservation. All unit input/restart/refresh/stop/clear attempts share the durable unit move fence. Freeze requires verified process-tree death and runtime session quiescence as separate recorded facts; stale PID is never death/signaling authority. Destination may not start without authenticated source fence proof bound to move ID, source/destination generations and manifest digest. Source `snapshotted→committing` and pre-fence self-heal race through the same DB transaction/CAS. Abort/start race is destination CAS. Destination `verified` is irreversible commit point; `verified→aborted` is forbidden. Move continuation input uses the shared durable delivery attempt, render verification and adapter receipt rule, with the exact Move step, driver, revision and lease rechecked on every poll. A recovered input never pastes or submits again. After the same destination launch and conversation are verified, an unknown continuation closes its receipt window and records a visible reason separately from conversation placement; source release and destination commit then free the destination for ordinary use. Known no-effect reservations retain that outcome. Closed continuation attempts preserve their unknown evidence without counting as unsettled queued user work for later placement; the active Move lease still blocks other input until terminal commit. Concurrent resumptions share one persisted settlement. No continuation receipt is invented.

Move latency and observation rules are owned by moves.md §12.6 and G3-MOVE-SPEED. On an
established LAN bridge with <50 MB dir/git carry, p95 budgets are 5 s preflight, 2 s recorded
turn end to freeze start, and 15 s freeze to verified/live destination. A service-owned driver
has no unit PID/process group: its state/epoch identifies the job; runtime termination excludes
the host service, controller/client ancestry and verified transport helpers.

A move lease suppresses actions, not current-turn observations. Verified UserPromptSubmit and
ordinary Stop commit working/idle on either host under current launch/lease revision, without
handoff, restart or queued input. Freeze-induced Stop/SessionEnd records frozen under the
expected phase; a delayed event cannot reverse a frozen lease. Process-stop proof remains a
separate verified fact. session_quiescent checks native session writers, descriptor write access
and verified native lock ownership; read-only transcript followers, editors and tail processes
are observers, not runtime drivers. Unknown writer evidence fails closed. Hard waits never match
the runtime's own prompt-bearing argv as an irreversible command; actual irreversible child work,
dialogs and other hard waits remain enforced.

After preflight/reservation, pre-copy while waiting for the recorded turn end uses bounded,
provisional content staging. It cannot prepare/start a destination or satisfy the source fence.
After unit runtime stop and writer-only session quiescence, final manifest hashes/deletions validate every retained byte and
only the delta crosses the frozen window; final recv/prepare still require source_stopped_at.
Every waiting pass commits source wait_reason with its state/event; ls/status expose it. Persisted
pre-freeze export failure is terminal: return its original error/remedy without respawn from op
calls, reconciliation or service restart. --when now interruption is attempted once. Preserve
same-model/provider exact-session window observations; session usage at/above landing ctx_limit
produces session.ctx_limit WARN and --ctx-limit remedy, never a silent arrival handoff. Performance
cannot weaken source-work preservation, writer-only quiescence or verified-destination commit.

Before fence, confirmed no-start authority permits rollback; after fence, source resumes only after authenticated destination abort/death confirmation, except explicit operator forced-destination-down flow. Timeout is not death proof. Preserve frozen 11, release-pending 12, in-progress 13 and forced rollback reconciliation decision without killing either unknown copy. Release verifies destination commit and source workspace digests, preserves changed work/unique commits and uses existing salvage/backup rules. Schema/move protocol incompatibility refuses mutation before leasing/freezing.

## 8. Offline migration and rollback boundary

Live-preserving migration is unsupported. A new owner lock cannot fence already loaded legacy code: old CLI writers, runtime hooks, StatusLine collectors, ticks, clear/sign-in/adopt helpers, move jobs, app mutations and framework callbacks can write without observing it. No preparatory Python release or production fallback is part of this migration. Apply refuses while any legacy writer can run, including live managed runtime processes, scheduler/tick entries or helpers. Units must be stopped, never deleted, before apply. Active moves and uncertain terminal or hook deliveries block cutover until resolved. Executable selection alone is not a fence.

`migrate check` is read-only and enumerates these blockers and all writer entrypoints. `migrate apply --operator` requires verified external authority and a verified offline maintenance state. Native scheduler changes require the separately authorized tracked install lifecycle; importer never silently disables real services. Offline verification must cover pinned hook executable paths, existing loaded processes and remote callers, not only the ordinary executable symlink. If writer absence cannot be established, return `migration_blocked` before snapshot. User code with arbitrary same-account access remains outside the application boundary in §3.

The maintenance plan in migrate check enumerates owned scheduler definitions/labels from the
install manifest, the exact native disable/remove actions for those unchanged owned entries,
verified active helper/process identities and the required stop/quit actions. In an authorized
maintenance window, stop managed units through normal stop (no deletion), quit the app/prevent
new app CLI mutations, disable/remove the listed legacy scheduler entries through tracked
installation maintenance, then drain CLI, hook, clear, sign-in, adopt and move helpers to verified
termination. Preserve unrelated/edited definitions and refuse migration if they still admit a
legacy writer. Run check again and apply only after all writer categories are absent; apply
rechecks before snapshot and never disables services silently. A paused writer that could resume
remains a blocker. Selector refusal prevents later app/candidate admission; it does not pretend
to stop already loaded legacy code. Preserve the maintenance actions and verified absence proof
in the migration journal so interrupted maintenance remains reviewable/recoverable.

A new native home may bootstrap only when no selector, database, legacy state, installation
record or unit artifacts exist. Editable configuration alone does not establish legacy state.
Bootstrap writes an accepted native generation and durably publishes its selector while holding
the owner lock. Existing homes require matching selector format, canonical-home filesystem
identity, generation, epoch and transactional acceptance before writable recovery or jobs.
Missing or inconsistent acceptance never authorizes initialization over existing state.
Migration reads bypass configuration loading so malformed legacy configuration remains visible
to offline inventory. An unrepresentable authoritative record or queue is a specific check
blocker; retaining its bytes in a backup does not count as importing its native behavior.

Native maintenance inspection records live or paused process identities from the host process
inspector and validates recorded scheduler definition ownership through the installation manager.
An absent recorded PID does not prove descendant termination; an unchanged definition does not
prove that a scheduler is unloaded. Missing complete process enumeration, legacy CLI/app/remote
admission fences or pinned hook/StatusLine path verification remains an explicit check blocker.
No file, environment value or command argument may supply replacement authority for that proof.

Representable stopped session records import through the unit store with deterministic unit,
launch and operation mappings, released launches, no process roots and no lifecycle jobs. Applied
permissions, capabilities and framework identity must be retained explicitly; missing evidence
never selects role defaults. Explicit restart resumes the saved native session even when no pane
remains. History imports retain their full public record through the native history projection.
Pending and delivered queues retain message IDs, order and revision; decision imports retain
IDs, exact text, status and answer order through native inbox/outbox consumers. Nonempty pending
policy, unsupported runner/framework state, unverified attachments, unknown fields and records
without a lossless native mapping block check. Sealing unsupported bytes in backup is insufficient.

The private journal records generation-owned database/sidecar and backup artifacts. Import and
its manifest digest commit together in the temporary generation, making an interrupted import
idempotent. Before publication and acceptance, reopen the native projections and compare imported
units, history, decisions and queues against the mapped inputs. Recheck the complete authoritative
manifest under ownership immediately before the enabling transaction. An unaccepted Rust selector
also refuses service dry-run readiness; acceptance always requires the matching database marker.

A stable `run/owner.lock` is held exclusively for import, repair and the service lifetime. `engine.json` records selector format, home identity, engine (`legacy|migrating|rust`), migration epoch and selected DB generation. File and directory fsync protect selector writes. A private migration journal records phase, checksums, manifest, created artifacts, rollback eligibility and verified writer quiescence. No directory timestamp infers success.

Phases, each restartable from journal plus selector:

1. Check offline prerequisites, unresolved deliveries, terminal move states, hook paths and install records without writing. Acquire ownership; recheck writer absence under lock. Block new admission through the selected executable while maintaining the verified offline condition.
2. Set `migrating`; seal and reopen a verified consistent backup of authoritative JSON, config, install records, framework state, launch/session ownership and referenced files. Preserve modes, session IDs, decision IDs/text/status, pending policy and queue order. Corrupt authoritative input blocks import; it never becomes an empty default.
3. Import into a temporary SQLite generation with deterministic IDs/mappings. Validate uniqueness, permissions, history, attachments/hashes, transcript ownership, unit/exec state, terminal move records and outside-home ownership. Import performs no user-repo effect. DB plus WAL cannot be backed up by copying one live file; use supported backup APIs when applicable.
4. Close/checkpoint and validate new store; fsync DB and parent; publish DB atomically and select Rust with all jobs/admission still disabled. The old engine remains inadmissible. On restart only the selected generation may acquire writable ownership. Ownership transfer never admits both engines.
5. Verify Rust service readiness with jobs disabled and lock held. Hooks from any stale legacy context are rejected/inert, never acknowledged as delivered or replayed; offline precondition means no live managed runtime should be producing them. Reconcile native session references without launching a different session or changing authentication bootstrap.
6. Commit `rust_accepted=true`, enable Rust jobs/admission and record the enabling event in one transaction. This conservative enabling transaction is the rollback boundary before any new Rust mutation. Only after acceptance may stopped units be explicitly restarted on the same native session IDs; preserve decisions, queue order and history. No automatic fresh-session substitution. Test all steps in disposable homes with injected managers.

Before step 6, abort may restore the verified backup and legacy selection under exclusive ownership, provided no native/user-file effect has occurred. After step 6, refuse backup restore or old-engine selection: keep new DB/WAL and files and repair forward. Reverse export is unsupported until separately specified and tested. Compatible native binary downgrade requires schema checks; no automatic schema downgrade. `migrate status` is read-only; `migrate abort --operator` is legal only before the enabling boundary.

Late/in-flight hook response uncertainty blocks apply along with terminal input uncertainty. No cached response may be replayed across engines. Missing transient observations during maintenance must not be fabricated as confirmed delivery. Installation/release links stay stable; platform-native assets have explicit platform names and checksums, never native bytes under a legacy `.pyz` name. Legacy published assets remain intact for pinned consumers.

## 9. Dependency and resource selections

Pin Rust stable `1.99.1`, edition 2024, in root `rust-toolchain.toml`. Workspace members are `crates/airship-protocol`, `crates/airship-engine`, `crates/airship`, `crates/airship-framework-default`, and `xtask`. The coordinator owns manifests and Cargo.lock. Exact crate versions below are selected from official library documentation. Use exact direct pins and committed lockfile; verify transitive versions/features/licenses and native APIs before acceptance. A documentation lookup is not a build result. If the installed toolchain differs, report rather than install/change it in a worker lane.

| Dependency | Selected exact version / minimal use | Official documentation |
|---|---|---|
| Tokio | `=1.54.1`, default features off; `rt-multi-thread,net,io-util,sync,time,signal,process`; no `full`; tests add `macros,test-util` only as needed. Async I/O, bounded channels/tasks and peer credentials. | https://docs.rs/tokio/latest/tokio/net/struct.UnixStream.html and https://docs.rs/tokio/latest/tokio/net/unix/struct.UCred.html |
| Serde, serde_json | `=1.0.229` with derive/std; `=1.0.154` default std. Typed wire serialization, bounded ingress, no arbitrary value authority. | https://docs.rs/serde/latest/serde/ and https://docs.rs/serde_json/latest/serde_json/ |
| clap | `=4.6.7`, defaults off; `std,help,usage,error-context,string`; builder only, no derive duplicate command inventory or color/suggestion dependencies. | https://docs.rs/clap/latest/clap/ |
| rusqlite | `=0.41.1`, `bundled,backup`, no ORM/async SQL wrapper/load extensions. The coordinator-owned lock must resolve patched bundled SQLite; required SQLite `3.54.1` with recorded source ID. Confirm actual libsqlite3-sys bundle before approval; never assume rusqlite version proves SQLite patch level. | https://docs.rs/rusqlite/latest/rusqlite/ and https://www.sqlite.org/changes.html |
| getrandom | `=0.4.3`, no optional backend; native random request/generation/channel IDs. No custom RNG. | https://docs.rs/getrandom/latest/getrandom/ |
| sha2 | `=0.11.1`, std only; content/manifests/idempotency hashes. | https://docs.rs/sha2/latest/sha2/ |
| libproc | macOS target dependency `=0.14.11`; safe process identity inspection. Linux uses bounded /proc reads in host module. | https://docs.rs/libproc/latest/libproc/ and https://docs.rs/libproc/latest/libproc/proc_pid/fn.pidinfo.html |
| rustix | Unit lifecycle wave, Linux target only `=1.1.6`, defaults off; `std,process` only for safe pidfd open and signalling. No additional feature is required for these APIs. | https://docs.rs/rustix/1.1.6/rustix/process/fn.pidfd_open.html and https://docs.rs/rustix/1.1.6/rustix/process/fn.pidfd_send_signal.html |
| tracing, tracing-subscriber | `=0.1.44` std; `=0.3.23`, defaults off, registry/std only with executable-owned redacting layer. No arbitrary Debug request dumps or SQL traces. | https://docs.rs/tracing/latest/tracing/ and https://docs.rs/tracing-subscriber/latest/tracing_subscriber/ |
| schemars | `=1.2.3`, derive, protocol generation feature enabled by xtask; generated draft 2020-12 schemas compared with frozen contracts. No runtime schema generation required. | https://docs.rs/schemars/latest/schemars/ |
| notify | runtime parity wave only `=8.2.1`, default macOS FSEvents backend, no event serde/debouncer package. Hints feed one bounded dirty-path set; overflow triggers rescan. | https://docs.rs/notify/latest/notify/ |
| rustls, tokio-rustls, rcgen | Host transport wave only: `=0.23.46` std/ring, TLS 1.3 only; `=0.26.6` defaults off/ring; `=0.14.10` defaults off/ring/crypto for independent service certificates. No public roots, PEM dependency or handwritten crypto. Confirm precise feature compatibility in coordinator lock. | https://docs.rs/rustls/latest/rustls/ , https://docs.rs/tokio-rustls/latest/tokio_rustls/ , https://docs.rs/rcgen/latest/rcgen/ |

Use stable `std::fs::File::try_lock` for lifetime owner lock; no extra file-lock dependency. Official API: https://doc.rust-lang.org/stable/std/fs/struct.File.html . Rust release source: https://doc.rust-lang.org/stable/releases.html . SQLite concurrency/checkpoint policy follows https://www.sqlite.org/wal.html . No PTY/parser/process-signal crate selected for the first vertical slice: tmux remains owner and process inspection is read-only. Terminal wave must evaluate maintained safe wrappers against the existing screen/PTY fixtures before adding dependencies; this is outside the first slice rather than permission for a placeholder backend.

Frozen initial control bounds (only the coordinator may revise with recorded rationale):

| Item | Bound |
|---|---|
| Tokio worker threads / blocking work | 2 executor threads; at most 4 active blocking jobs, one writer thread plus two bounded reader contexts; admission semaphores before spawning work |
| Local clients / bridge peers | 32 local connections; 8 host bridge channels; idle unauthorized handshake deadline 2 s |
| In-flight requests | 8 per connection, 64 global; bounded admission queue 128 entries and 8 MiB; reject before acceptance when full |
| Durable operation admission | 1,024 nonterminal operations per home; 200,000 operation rows per generation, 10% reserved recovery capacity, ordinary admission stops at 180,000; full results 7 days/tombstones 8 days, unknown/unresolved never prune |
| Per request | 1 MiB frame, depth 64; at most 1 MiB canonical non-secret payload; ordinary deadline 30 s, hook RPC 2 s, service shutdown 10 s; long operation acceptance does not imply a 30 s lifetime |
| Subscriber | 256 queued events or 1 MiB retained bytes, 30 s maximum behind; 32 subscriptions; aggregate outbound retained bytes 8 MiB; no producer blocking |
| Snapshot/replay | 256 KiB chunks, 16 MiB snapshot materialization global, one active materialization plus one waiting; SQLite snapshot transaction ≤5 s; snapshot stream ≤30 s then resync; after 3 consecutive oversized resyncs CLI store_busy with status --brief remedy |
| Public text | ≤16 MiB UTF-8 bytes per value, chunked hashed bulk route above 512 KiB; smaller semantic limits remain; overflow content_too_large |
| Event | ≤16 KiB redacted payload; ≤100k/64 MiB/7 days journal; no large text/binary bodies |
| SQLite | cache ≤8 MiB writer, ≤2 MiB per reader, mmap disabled initially; checkpoints every 30 s/4 MiB; read pressure at 32 MiB WAL, write backpressure at 64 MiB |
| Remote control | 8 in-flight per host channel, 32 global; connect deadline 10 s; reconnect delay 1→30 s with jitter; control queue separate from two bulk transfers globally / one per destination |
| Observations | dirty paths max 1,024 then full rescan flag; parse at most 1 MiB or 10 ms per turn, reschedule remainder; incomplete record buffer max 1 MiB with visible parse diagnostic |

Bounds are not performance claims. They fit under migration plan's proposed 64 MiB idle/128 MiB hundred-unit service budgets but require release benchmark proof. A single over-limit snapshot must return explicit bounded failure/resync; do not spin forever on impossible resync or silently return partial status. Testing.md §11 fixes the benchmark profile; the harness lane records concrete fixture digests before measurement.

Runtime observation continuations share one remaining-byte/deadline budget across native
process discovery, session PID records, rollout selection, transcript prefix verification,
transcript ingestion and context-tail reads. A turn never renews that parse budget between
stages. One selected unit may retain an unfinished discovery or unpublished parsed candidate;
the next pass resumes that unit before advancing the round-robin cursor. Continuations retain
launch, pane, session, unit revision and exact native process identities. Descendant traversal
retains its parent, child and verification cursors across turns. A changed or exited descendant
discards only its own file evidence and dependent ancestry; stable siblings retain completed
file discovery. A completed traversal is reused until that file-discovery pass finishes. A parsed candidate
becomes complete only after fresh open-file evidence and unchanged native file metadata,
screen and activity evidence agree. Incomplete candidates cannot authorize policy application
or session binding. Native tmux snapshots, kernel/filesystem calls and one bounded macOS
open-file helper remain cooperative: their execution cannot be preempted by the parse deadline.
The macOS helper retains its one-second child deadline; after that helper consumes a turn,
remaining parsing resumes in a later pass with retained fenced evidence. These bounds do not
claim a hard ten-millisecond wall-clock limit for native helper or filesystem execution.

Terminal doctor peer probes use the private `DoctorProbe` delegated principal. Only a received,
channel-bound `host check PEER` may produce it, and only for that exact peer within the original
deadline. The worker is the authenticated origin; the original requester identity is attribution,
never forwarded operator or unit authority. Destination admission permits plain local doctor only,
with no arguments, body, unit scope, repair, canary, mesh or further forwarding. Its caller has
empty capabilities, read-only scope and no verified operator identity. Normal delegation still
refuses onward forwarding.

The initial SSH deployment invokes `init --host-mode` with a bounded `airship/bootstrap/v1`
stdin document containing the exact target home, an Asks-first worker publication, the
controller's public enrollment and enrolled peer anchors. This is the explicit enrollment
exception to ordinary bare-SSH admission; it never constructs a verified external caller.
The writer requires a fresh database/home or the exact persisted bootstrap payload, refuses
controller configuration and pre-existing unit/operation/installation state on first enrollment,
validates all certificates and publication identity, and commits bootstrap intent before publishing
host.json or generating identity. An exact retry may finish its original enrollment and host-mode
installation; it cannot change settings, permission or scheduler options, rotate pins or enroll a
different controller. General privileged SSH calls retain the ordinary refusal. Existing service
maintenance uses mutual TLS and delegated authority. Native test mode refuses the CLI's real
bootstrap manager path before creating state; writer tests inject service managers independently.

## Uninstall maintenance ownership

Uninstall commits its exact deletion and terminal identities through the current writer, fences
new writer mutations and periodic work, and drains connections and jobs. A private
`_uninstall-owner` process resumes only an already committed maintenance intent after verified
external-process admission. It starts no unit reconciliation or scheduled jobs. The registered
service releases its lifetime lock before this independent maintenance process opens the store.
The maintenance process exposes the existing authenticated private IPC and transport endpoints
for the bounded completion request; it exits after thirty seconds without one.

Uninstall and identity-migration maintenance admit the read-only unit revision alongside
verification roots so fresh caller admission can fence its cached authority rows. These reads
retain owner validation; ordinary mutations remain fenced throughout maintenance.

The completion request closes the maintenance writer and reacquires the same exclusive owner
lock, retaining the accepted authenticated connection while performing cleanup. The transport
identity and channel authority remain in memory until the final reply. Native tmux registration
is quiesced before exact recorded server teardown, preventing an automatic replacement server.
The service manager may then unregister the original host service without killing the
maintenance process: launchd definitions abandon the original process group and systemd uses
KillMode=process. Only the final maintenance reply proves completion. A missing final reply is
unknown; remote inventory remains available for operator recovery and is never removed merely
because preparation succeeded or the connection closed.

The private `_host apply` uninstall body names the enrolled controller and destination. The
worker checks these against the authenticated delegated channel and its applied host document.
`host rm --uninstall` preserves the inventory until it receives completed=true. It does not infer
unit-stop authorization from --force. No raw SSH request or environment value grants uninstall
authority.

Deployment's authenticated `_host apply` may additionally carry public `deployment_peers` anchors.
The worker accepts these only from its already enrolled controller, for hosts in the pushed
inventory. Existing matching pins are unchanged; replacing, revoking or re-enrolling an existing
pin is refused. Peer anchors use the normal append-only writer inventory and channel invalidation.
Deploying all hosts distributes the complete enrolled peer set for terminal doctor mesh probes.

Machine approval binds inventory creation to a deterministic request key derived from the proposal
identity and exact host/SSH pair. A retry may use an existing inventory entry only when the original
successful host-add operation proves that binding and the SSH route and Asks-first policy still
match. Approval completion checks the decision revision and inventory binding, saves the final health
report, clears a prior inline failure and answers through the normal durable delivery queue in one
transaction. Failure leaves the decision open with its inline error. Rechecking authority inside
one accepted host operation uses process/channel revalidation, without admitting a second request
on the caller's single-mutation connection.

## Enrolled controller identity migration

Controller placeholder migration uses `transport::inventory::Request::RotateHost` before any
peer ID migration. A persisted rotation intent fixes the replacement host, generation, public
certificate and enrolled peer snapshot. Private key material stays in private identity files.
The replacement certificate includes the exact old and new host/home SANs so a local crash
between identity activation and configuration publication can still reopen the old store.

An old-controller authenticated channel may stage the replacement pin for the same home and
generation. This appends a rotated peer-trust revision while retaining the old pin. A channel
authenticated by the replacement endpoint must migrate that peer's applied controller and
inventory IDs; the peer then appends revocation of the old endpoint. Both transitions are
idempotent and invalidate existing channel authority. A caller retries the persisted transition
over a fresh authenticated channel; a lost reply is never treated as proof of success. The
controller probes the replacement-authenticated migration first on retries, so a committed peer
transition remains recoverable after the old pin has been revoked.

The controller records each migrated peer acknowledgement before activating its replacement
private identity. The writer compares the entire current enrolled inventory with its persisted
snapshot and refuses concurrent trust changes. Local configuration publication then performs
the existing stable-ID migration and commits the rotation. Pending rotation fences unrelated
writer mutations and periodic jobs, including across service restart. Offline enrolled rename
requires the foreground service so the CLI never assumes service-channel identity.

For approval deployments, the writer rechecks the exact open proposal revision and host identity
in the transaction that persists copy/enrollment intent. A later successful inventory removal or
replacement invalidates the proposal's original host-add ownership proof, even if the new entry
reuses the same SSH alias. SSH routing is reread after discovery before accepting that intent.

### Adopted-pane service ownership

An in-place adoption saves the foreign socket, pane id, pane-root native identity and exact
runtime native identity. The runtime may be a verified descendant of the pane root. Every
observation, input claim, terminal read and stop checks both identities and their ancestry;
the runtime identity is the managed caller principal. The enclosing shell gains no unit authority.
Adoption registration reserves ordinary unit capacity and records external-effect intent before
pane tags change. Exact session binding requires matching adoption evidence. Release clears only
that pane's saved tags and the unit's authority, preserving the runtime and shell.

Explicit `adopt --runtime-home PATH` narrows session discovery to the selected canonical runtime
configuration directory. It must be absolute, a directory and owned by the verified runtime UID,
which must also match the service UID. It never replaces caller verification or pane/runtime
ancestry and exact-session evidence. Save its adapter-specific environment key on the unit's
launch specification before adoption registration, so later reads, delivery and session export
use the same home and reparenting resumes there. Automatic discovery never searches other homes.

Adoption executes as a service-owned durable session job. Acceptance precedes waiting or pane
mutation. Clients follow that operation with bounded read requests and emit progress while it
runs; loss of the original request stream does not repeat adoption. An intended job is never
claimed twice. Reparent prepares the ordinary replacement launch before stopping the runtime,
archives the old binding, then launches on the managed server. Source tags are removed after
replacement; an uncertain outcome remains inspectable through the accepted operation.

Notification projections and dedupe conditions commit with their owning state transitions.
Decision creation commits a notification event and a decision event; live publication and replay
carry both in sequence order. Notification control events contain sequence, type, level and unit,
while notification text remains in the projection. Reading notifications or updating dispatch
claims, delivery outcomes or app-seen time does not invalidate control subscriptions.
Unit acceptance-expiry maintenance invalidates subscriptions only when it commits a state event;
a pass with no expired acceptance preserves live subscriptions and watch heartbeats.
The notification sequence survives projection pruning. External notification channels claim each
event durably before spawning; an interrupted or failed claim is retained as unknown and is not
retried automatically. The durable control event log is independent of projection retention.

## Durable move service jobs

The private move-job principal is separate from external, unit and framework-helper
principals. The source writer constructs it from a persisted move record. Its delegated
scope binds move and unit identity, both host/database generations, destination role,
driver epoch, controller revision and manifest digest. Forwarding rereads that record
before and after connecting. Only private move host operations accept this principal;
it grants no general command or operator authority and cannot forward onward.

Peer move receipts are accepted over the enrolled service channel and stored separately
from locally authoritative role records. Immutable binding and driver must match, and
receipt revisions cannot regress or change contents at an equal revision. Destination
start, source release and rollback consult those receipts inside the writer transaction.
A destination abort never asserts process death merely because a unit lookup failed:
a recorded launch intent requires a verifiable current unit and owned teardown.

A remote evacuation controller reads movable source units and destination capacity using
its revalidated live caller, then sends an authenticated advisory assignment plan to the
source. The source revalidates every unit, lease, move policy and destination against its
own state before creating independent durable source jobs. Destination reservations still
apply local policy and capacity atomically. This does not delegate onward forwarding or
allow a local CLI body to establish caller authority.

Runtime transcript file notifications on macOS and directory notifications elsewhere wake the shared
incremental observation readers. Duplicate notifications with unchanged native file identity, size
and modification timestamps do not repeat observation work. Removed or renamed watched files rearm
the watcher through reconciliation. Watch registration sets are rebuilt only when the active
transcript map changes; failed registrations and rescan hints still rearm existing paths.
Cache retirement scans run when active launch membership changes. Unchanged polls reuse that
membership and the registered watch topology.
The dirty-path set is bounded to 1024 paths; watcher errors and rescan hints invalidate
observation timing and request reconciliation. Watched transcripts reconcile every 30 seconds;
unavailable watchers and unresolved transcript paths fall back to one-second observation.
Deferred adapter work, including context-tail reads, schedules a follow-up even when the
transcript has not changed. A rejected observation commit retries at the one-second attention
cadence until publication succeeds; a second file notification is not required.
Notifications never establish session ownership or replace native process/file evidence.
Move leases suppress automatic input and framework actions, not native observation. Reconciliation
of stale working uses the adapter proof in runtimes.md §6.1 and commits through the ordinary launch,
session and revision fence, including after cancellation or service restart. No synthetic Stop or
delivery receipt is emitted. Incomplete observations remain closed to input.

Fallback observation sweeps share pane listings for at most five seconds on the same native
socket, anchoring the next fallback deadline to the native snapshot time rather than its reuse.
Screen captures may be reused only with identical native pane, launch, command,
geometry and verified process start identity, and an unchanged activity timestamp strictly
older than the capture second. Same-second activity and clock regression require recapture.
Transcript changes, pending discovery and attention states require fresh terminal evidence.
Fallback process-tree, descriptor and transcript identity checks remain unchanged. Unchanged
observation commits do not rewrite retained-session metadata or invalidate reader snapshots.
After a complete, unblocked observation commit proves no change, identical projection/fence,
events, retention order and reset inputs may reuse that no-op result at the same writer row-change
revision. The bounded proof cache excludes notifications and blocked observations, invalidates
on other writes, and retains proofs across maintenance that only updates clock-floor and
historical event/operation retention. Native process, descriptor and file verification still
precedes every fallback; the cache only avoids repeating an unchanged SQLite transaction and
its write-reserve preflight. Fresh owner/path admission still precedes a cached reply; any
changed proof takes the normal transaction, fence, pressure and publication path.
Acceptance expiry is requested only while accepted lifecycle jobs exist; stable audits do
not advance the database clock floor through an empty expiry transaction.
Empty move, delivery and controller-tag work sets are reused only while the writer revision
is unchanged. An empty pending runtime-policy set follows the same revision gate; nonempty
sets still read and verify each unit policy before application. Nonempty work retains its existing
polling cadence, including timed retries and retention. New committed work invalidates the empty result on the next 250-millisecond pass.
Background caches may sample the last completed writer revision in memory while the actor is
idle or doing checkpoint housekeeping; it is unavailable throughout request handling and
maintenance, which forces the existing actor revision request. Completed revisions are published before checkpoint
housekeeping so a reply does not force observers back into duplicate database requests.
Requests without row changes do not repeat the post-request WAL scan; idle ticks, mutations
and due checkpoints retain it, and request admission keeps its existing WAL pressure checks. Observation and unit requests
reuse the owner/path validation already completed at admission for their immediate WAL scan;
actual checkpoints still validate ownership before checkpoint effects.
This hint never authorizes callers or effects; those retain fresh owner, path, authority and
native identity validation.

Authenticated bridge Hello exchanges supported private protocol minors and capability names.
Peers select the highest common minor and intersect capabilities; delegation-v1 is required.
The current bridge advertises delegation-v1, multiplex-v1 and bulk-v1. Missing required
capabilities or incompatible versions refuse before request admission with an upgrade remedy.

The origin retains one framed SSH/TLS control bridge per peer and a separate bridge for
transcript, terminal, search and move bundle traffic. Binary uploads use dedicated channels.
Sequence numbers route concurrent replies without changing durable request keys or caller
bindings. Each bridge admits at most eight in-flight requests, with 32 control requests
globally at the origin. Bulk admission has its own two-request global budget and one request
per peer. Reads are driven independently of dispatch and reply writes preserve whole-frame ordering. A disconnect marks pending
requests unknown, never replays them, and delays the next connection attempt exponentially
from one second to 30 seconds with jitter. Thirty seconds of stable connection resets backoff.
Trust changes invalidate cached channels and all admitted callers retain channel fencing.

Move launch lineage is independent of terminal placement. A destination with no local pane
creates a new terminal session while retaining the previous launch identity. Only an existing
stopped local pane may respawn. Move recovery owns reconciliation while either local move role
is active. Abort may retire a launch intent without a client or process root under the unit gate;
a recorded client requires native absence and client death proof or owned process teardown.
Destination effects with a reported failure wait for source recovery instead of polling the same
unknown effect indefinitely.

Controller move planning gathers authenticated source inspection and destination probes separately.
The source accepts a plan only from a delegated verified caller and revalidates the unit revision,
launch, native session and source policy before creating its durable job. This grants no onward
caller forwarding. Unknown verification observations retain their phase deadline and identical
observations do not increment move revisions. Destination dialogs fail verification with their
kind and a terminal recovery instruction; startup verification is bounded to sixty seconds.
Binary recovery deployment preserves move journals and may finish with config_pending and the
worker's config_error. Permission publication remains queued and unacknowledged until the move
clears, after which the normal pending-push retry applies it.

Cross-host launch environments rebuild HOME, USER, LOGNAME, PATH, temporary and runtime/XDG
roots from the destination service and configured command path. Source project-relative values
are mapped independently. Rollback retains the source launch environment and native session.

Move reservations compare the driver's host, operation, generation and epoch; heartbeat time is
renewable progress, not authority. Controller plans recheck current local source checks and carry
the fenced source context observation into the durable job. Destination abort retains the original
failure through source restoration. Codex tail receipts seed their parser from the validated native
session header and read only records after the persisted receipt baseline.

After confirmed cross-host destination death, abort closes the imported unit record while retaining
its workspace, transcript, terminal evidence and history. A later move may reopen that closed
identity under a new destination lease. Imported source launch lineage is retained independently
of any verified stopped local pane; respawn requires that pane's native birth stamp and a recorded
local root for the same immutable unit. Active identities or leases from other moves refuse reuse.

## Durable work-only recovery checkpoints

Recovery checkpointing is opt-in and service-owned. `checkpoints.enabled` defaults to false,
`units` and `pull_hosts` default to empty lists, and `interval_seconds` defaults to 300
(clamped to 60–86400). Each service runs a separate checkpoint worker, outside the main tick,
checking at most four explicitly named local units and eight explicitly named enrolled peers
per pass. Configure the controller's `checkpoints.pull_hosts` to retain copies when a source
becomes unavailable; enabling only local capture does not provide source-offline recovery.
The worker never changes native service registration or starts a runtime session.

A checkpoint is an immutable, content-identified directory under the engine checkpoint path.
The capture records the unit ID, launch ID, runtime, exact session ID as metadata, source host,
and wall-clock capture time. Its Git bundle contains HEAD and all referenced history, including
unpushed commits on other branches. A separate binary index patch and selected working files preserve staged,
unstaged, deleted and nonignored untracked work. Branches, tags and remote-tracking references are restored without remote URLs;
reflog-only unreachable commits are outside this contract. Git root repositories with a committed HEAD are supported; symlinks,
submodules, special files, active Git operations, and tracked ignored files refuse capture.
Ignored untracked files are never walked or copied. Known credential/environment/key paths
and configured runtime homes are excluded from untracked content. If those paths appear in
reachable history or staged changes, capture refuses, since a full history bundle cannot safely
omit them. Repository content can contain arbitrary secrets under ordinary filenames; explicit
opt-in requires reviewing the repository's content and ignore rules before allowing replication.
No runtime credentials, environment values, native session logs or runtime homes are collected.

Bounds are 1024 working files, 32 MiB per checkpoint, 32 retained artifacts and 256 MiB per
store. Peer pulls use the existing authenticated service bridge with 32 KiB artifact chunks;
metadata is bounded to 512 KiB and total payload never appears in a public envelope. A pull
selects at most four newest unseen checkpoints from distinct source units and at most 32 MiB
of artifact payload per pass, with a 120 second peer deadline. Pulling requires existing enrollment and verified
operator authority; managed units, callbacks and onward delegated forwarding gain no rights.
A failed transfer remains in `import-pending`; the same receipt can retry its idempotent chunks,
while a different transfer is refused until that pending artifact is inspected.
Crash remnants and unverifiable/unrecognized artifacts consume capacity and are preserved.
No retention policy deletes such material to meet its bounds; admission instead fails closed.

Files and directory entries are fsynced before the verified temporary directory is renamed
into its content-addressed checkpoint identity, followed by parent fsync. A crash before rename
leaves a pending artifact, never a discoverable completed checkpoint. Integrity is checked before
publication, restore and retention deletion. Retention removes only recognized verified artifacts.
Restore creates a fresh destination exclusively and refuses existing paths, symlink destinations,
parent traversal and protected homes. A failed restore preserves its partial destination for
inspection and never overwrites it on retry. It restores Git history/index/work files, verifies
Git objects and syncs the destination; it creates no unit, stop proof, move lease or runtime.

Capture reads a live workspace, without quiescing the runtime: individual files are checked for
stable identity/size/time while reading, and changed HEAD/index abort publication. Cross-file
application consistency is not guaranteed. Responses label this as work-only, include snapshot age
and captured identity metadata, and make no native-runtime resume promise. Exact session startup
continues to require the existing move fencing contract. Listing reports retained receipt metadata;
restore/export/GC additionally verify payload integrity and refuse damaged content.

A startup hook alone does not publish idle readiness before the current native observation is complete
or the adapter and fresh-launch boundary verify first-input readiness.
Working and attention hooks remain visible while transcript verification is pending. A fresh unit
may retire a terminal left by a closed unit with the same name only after matching the immutable
unit, pane and launch identities, confirming the recorded process tree is stopped, and checking
that no move still holds the former unit. An existing unit returning to that host retains its own
stopped pane and launch history.
Retiring a closed terminal also clears its saved pane reference through the writer, retaining the
native session and history. Absent-terminal recovery finishes that same fenced, repeatable update
before a fresh launch; future returning moves then create a new terminal instead of reusing a
retired pane identifier.

Explicit Close preserves all original pending/unknown queue rows, attempts and delivery operations while archiving the owned unit. History exposes `delivery_unsettled` for the retained unit and its immutable `unit_id`; `queue ls` and operation inspection remain available after closure and service restart. History resume still refuses unsettled work with the specific archived-input reason. Inspection does not itself authorize editing, cancellation, replay or retargeting. Stop and Restart retain the exact known native identity when an unsupported terminal conversation change is observed. A positively contradictory owned source reports changed conversation evidence; source absence alone reports unavailability without inventing a new identity.
