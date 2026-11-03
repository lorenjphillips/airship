# Moves

`airship move` takes a running unit (lane, agent or orchestrator; Claude Code or Codex) from one host to another. It suspends the unit on the source and resumes the same session on the destination, starting from the last completed step. The same machinery backs `airship evacuate`, drag-and-drop in the app and the app's evacuate offer.

Moves are a first-class feature with no "experimental" label. Every failure ends in one of three ways:

1. **Preflight prevents it.** The move is refused and nothing is touched.
2. **The move rolls back.** The source resumes and the work is intact.
3. **The move stops in a named state** with a remedy, and `move resume` or the tick finishes it.

Related specs:
- [00-architecture.md](00-architecture.md): hosts, controller, units, the envelope.
- [cli.md](cli.md): global flags and the exit-code table.
- [config.md](config.md): `config.json`, `host.json`, per-host keys.
- [runtimes.md](runtimes.md): the adapter interface.
- [frameworks.md](frameworks.md): the framework `move` block and runners.
- [tmux-and-decisions.md](tmux-and-decisions.md): the tmux server, adopt, the inbox, the tick.
- Permission modes are defined in [config.md](config.md) §6.
- [app.md](app.md): the macOS app.
- [testing.md](testing.md): the gate.

Native engine moves uses maintained archive/hash/process interfaces with the same path/type/size and digest protections; service.md owns transaction/effect boundaries.

---

## 1. Guarantees

Each guarantee is a test assertion (§24).

| # | Guarantee | Enforced by |
|---|---|---|
| G1 | **Never two live copies.** | Freeze confirms the source process tree is dead and the session is quiescent before the snapshot. D cannot start a process until the source record passes the **fence** (CAS `snapshotted → committing`). After the fence, S rolls back only once D's abort is confirmed. |
| G2 | **The source keeps everything until the destination is verified.** | Export only reads. Source files change only in `release`, and `release` runs only after D records `verified`. |
| G3 | **Every carried byte is checked.** | Every bundle file and the manifest carry a sha256. After the rebuild, D checks each file's content and mode, that HEAD equals `manifest.head`, and that `git write-tree` equals `manifest.index_tree`. |
| G4 | **Every crash point can be resumed.** | The S and D records are authoritative and every op is idempotent. `move resume <id>` works from any controller, and the tick resumes moves automatically. |
| G5 | **Nothing changes before preflight passes.** | `move` runs the same report as `move check`. Any `fail` exits 6 with nothing touched. |
| G6 | **Work that differs from what was verified is never deleted.** | `release` and `abort` re-hash before removing anything. On a mismatch they keep the directory, or rename it to `…-salvage-<id>`, and report it. |
| G7 | **No push, no forced ref move, no deletion of a branch with unique commits.** | The branch rules in §9.2. |
| G8 | **Nothing prompts.** | Every decision is either a check result or an exit code. Operator answers travel verbatim. |

---

## 2. Model

### 2.1 Layers

| Layer | Treatment |
|---|---|
| Workspace | Carried and verified (§7–§9). |
| Session | Carried and resumed by its exact id (§11). |
| Process | Restarted. Only `--when now` loses the turn in flight, and the resume prompt tells the agent so. |
| Host-local | Dependencies are not installed (§10). Docker, ports and logins are checked, never copied. |
| Control | Travels with the unit: the unit spec, unit state, the unit dir `$AIRSHIP_HOME/units/<unit>/` (`spec.json`, `exec.json`, `runner.json`, `result.json`, `handoff.md`, `prompts/`), and the decisions the unit owns. Files the runtime adapter generates on each host (per-session settings, briefs) are regenerated on D, never copied. |

### 2.2 Parties

- **S** is the source host and **D** is the destination host.
- **The driver** is whichever host runs `airship move`. It must hold the inventory, so it is normally the controller (see [00-architecture.md](00-architecture.md)). It may also be S or D.
- Hosts never talk to each other. The driver relays everything over its ssh ControlMaster, using authenticated service host operations through the byte bridge on the remote host. The path is relative because ssh starts in `$HOME` and a quoted `~` does not expand.
- With only one host in the inventory, `move` refuses with exit 6 `single_host`, hint `airship host add`.

### 2.3 Identifiers and authority

The public move id remains `mv-<UTC yyyymmddThhmmss>-<unit[:32]>-<4 hex>`.
SQLite source/destination records are authoritative on their respective hosts; driver progress is
derived and reconstructable. Legacy `.src.json`, `.dst.json`, `.drive.json` and `.events.jsonl`
are importer inputs, not native concurrent writers. Files remain under moves/<id>/ for bundles,
partial transfer staging, retained bundles and redacted operation logs. Mode is owner-only.

Storage mapping: source phase/spec/stop proof/digest/decision-parking/driver epoch are source
rows; destination phase/reservation/created-artifact provenance/session import/exec hold/go
attempt are destination rows. Placement reservations and move lease commit with unit revisions;
state transition and event commit together. Internal host calls carry authenticated job scope,
move ID, source/destination database generations, manifest digest and phase epoch.

Source lease admission refuses pending or uncertain delivery state atomically with the lease.
Queue and attempt transfer is not part of the move carry contract; the source remains available
for inspection. A native session without an authentic conversation ID cannot move until its first input completes on the current launch. Unknown input cannot become a fresh destination conversation.

The source writer captures the current conversation revision, native ID, input consumption,
history and authenticated-source facts in the move record. Caller-supplied copies cannot replace
those facts. Freeze, snapshot and commit refresh monotone facts from the original source launch;
a changed session or conversation revision refuses cutover. Destination import retains revision
and consumption while its new launch must authenticate its own native source. It refuses an older
incoming revision when that host retains a higher revision for the same immutable unit.
Exact resume and authorized rollback retain the original conversation facts. Explicit fresh or
handoff creates the next revision with distinct unused facts and the adapter's optional expected
ID. Allocation belongs to that adapter; an absent destination ID remains absent and never falls
back to the source ID. Exact resume uses the original authenticated ID. Replaying the same
destination launch never advances revision again. Original facts remain
inspectable. Legacy records can acquire this snapshot only from the still-matching source unit,
launch and session at a source transition; a destination cannot infer missing facts as fresh.

Initial destination reservation carries the specification returned by the source writer, including
its captured conversation facts, just as reservation recovery does. The destination requires exact
agreement with the authenticated source record for role, binding, driver authority and specification.
The source record carried by the delegated request is the authority for this comparison; a source
driving its own move does not need the configured controller online when peer trust is already enrolled.

## 3. CLI

```
airship move <[host:]unit> --to <host|auto> [--when idle|now] [--after-blockers] [--leave ID[,ID…]]
             [--carry auto|resume|handoff] [--model M] [--effort E] [--ctx-limit N] [--rename NEW]
             [--workspace PATH] [--note TEXT] [--strict] [--detach] [--json]                       agent_safe
airship move check <[host:]unit> --to <host|auto|all> [--workspace PATH] [--when …] [--leave …] [--fresh] [--json]   read
airship move ls [--host all] [--active|--attention|--recent] [--json]                   read
airship move show <id> [--json]        records, report, events, phase timings, recovery commands
airship move wait <id> [--timeout S]   exits with the move's terminal code
airship move resume <id> [--take-over] continue or finish, idempotent (the tick runs this)   agent_safe
airship move cancel <id>               only before freeze → exit 5                       agent_safe
airship move rollback <id> [--dest-down=<host>]
                                       the plain form needs D's abort confirmed; --dest-down is operator-only
airship evacuate <host> [--to h1,h2|auto] [--when idle|now] [--only a,b] [--include-orchestrators]
                 [--after-blockers] [--parallel N] [--dry-run] [--json]
                                       agent_safe, except --when now, which is operator-only
```

Internal ops all take a move id, return the standard envelope and are idempotent per id:

```
airship _move check-source | check-dest | reserve | export | send | recv | prepare | fence |
              commit | release | finalize | abort | rollback | cancel | show | units | gc
```

**Rules**

- `check`, `ls`, `show`, `wait`, `resume`, `cancel` and `rollback` are reserved words, and no unit may be named one of them.
- `--to auto` picks the best host by placement whose check passes. The report lists every host it considered. A unit with owned containers prefers hosts tagged `docker`.
- `--detach` returns `{move_id, log}` with exit 0 once preflight has passed and the driver has started.
- `--when now` interrupts the current turn (see §12.1). Hard waits still hold.
- `--rename NEW` gives the unit a new name on D. Use it when the name is taken there.
- `--model`, `--effort` and `--ctx-limit` override the values the unit will resume with on D (§11.7).
- **Operator-only forms** are `rollback --dest-down` and `evacuate --when now`. They are `agent_safe: false`, are refused with exit 6, code `operator_only`, from a managed pane, and need `--operator` from an external caller (caller identity: [cli.md](cli.md) §4.1).
- **Targets.** A `[host:]unit` may name an `other` row (a pane on a watched tmux server). `move` then adopts it in place first and moves it as one operation, and preflight shows the step "adopt in place (pane default:%7)".

---

## 4. Phases

### 4.1 Driver phases

The app label for each phase is in brackets.

```
PREPARE: fully reversible; S files untouched; D runs no process
 1 preflight  S check-source · D check-dest (+ "have" tips); read-only → report        [checking]
 2 reserve    D record `reserved`: slot, name, landing path; TTL 2 h; placement counts it
 3 quiesce    S lease; wait for recorded turn end and every hard wait; pre-copy   [waiting for idle]
 4 freeze     S fast re-check of D → kill the tree (+ cwd strays in an owned worktree)
              → confirm dead → session quiescent → source_stopped_at                    [stopping]
 5 snapshot   S bundle + manifest (manifest written last)                               [packing]
 6 transfer   S → driver → D tar stream; D verifies every sha256 → `staged`             [copying]
 7 prepare    D repo, worktree, commits, staged/unstaged patches, files, digest and index-tree
              verify, session import, unit dir, decisions committed as `moving` → `prepared`
                                                                                         [rebuilding]
COMMIT
 8 fence      S CAS snapshotted → committing (refused if rolled_back or cancelled)
 9 start      D CAS prepared → starting; start the unit idle, with no prompt             [starting]
10 verify     D: alive, same session id, ready for input, no login/trust/picker screen
              → `verified`   ← COMMIT POINT (durably committed on D)                               [verifying]
11 go         D activates decisions, delivers the resume prompt once through the ready gate
              → `live`                                                                   [handing over]
12 release    S archives "moved → D", kills the frozen pane, removes the owned worktree if unchanged,
              writes the backup ref, retains the bundle → `released`                     [cleaning up]
13 finalize   D clears move tags, deletes the staged bundle → `committed`                [done]
```

### 4.2 Jobs and autonomy

Export, prepare and commit are durable source/destination service jobs, with persisted intent,
phase/epoch and effect receipts. Driver follows committed events/host reads rather than owning
mutable record files. Destination remains autonomous after commit acceptance: reach verified/live
or abort with confirmed process death before verified. It can never abort after verified.
A unit with no session yet uses fresh strategy with its original prompt; every established
session retains its exact session ID. Service restart does not lose a job or spawn a second unit.

### 4.3 Idle resume and the exec hold

The two-phase commit depends on D doing no work before verify:

- **TUI units** (every interactive Claude or Codex session) resume with no prompt and sit at the input box (§11).
- **Runner and command units** (framework lanes whose runner calls `airship exec`; `lane run -- argv`) are restarted, not resumed (§11.4). D starts the runner with `AIRSHIP_RESUME=1`. While the unit's D record is `starting` or `verified`, `airship exec` blocks at the **exec hold**: it records the exec held_at state in SQLite and waits until the destination record is `live` (it continues) or `aborted` (it exits 75, and the runner treats that as interrupted). Command units with no `airship exec` call are not started until `go`.

So no unit runs an agent turn before the commit point.

---

## 5. Records and state machines

### 5.1 Durability and legality

Every legal transition is a short SQLite transaction: verify authorization/job epoch, expected
record revision and unit lease; commit state/effect intent/event together. External filesystem,
Git, process and native-input work occurs outside the transaction and is reconciled by durable
receipts. See service.md §§6–7. Repeated `(move_id, role, phase, epoch)` returns/resumes the same
operation. No process or prompt is repeated merely because its reply was lost. Illegal edges
are refused, including verified-to-aborted and source rollback after fence without abort proof.

```
leased → quiescing → frozen → snapshotted → committing → released
   │         │          │          │             │
   └─────────┴→ cancelled (nothing touched)      │
                        └──────────┴──→ rolling_back → rolled_back
                        committing → rolling_back only with dest_abort_confirmed=true
                                                   or forced_dest_down="<host>"
```

Fields:

| Field | Meaning |
|---|---|
| `driver{host, operation_id, epoch, service_generation, beat}` | Durable driver-job lease (§5.4); a retained legacy pid is diagnostic only and never identifies an independently killable job. |
| `to`, `when`, `leave[]`, `note`, `opts` | The request. |
| `spec` | The full resumable unit spec. It contains runtime, role, caps, model, `model_source` (`explicit`, `tier:<t>` or `default`), effort, `ctx_limit` with its source, mode (`tui` or `exec`), tags, cwd, `owns_worktree`, `branch_created`, `session_id`, `on_move`, framework identity, and the launch prompt. |
| `wait_reason` | Nullable current wait reason; every waiting pass commits it on S with the move revision/event, and source move projections expose it in ls/status. Clear it when advancing. |
| `last_step`, `frozen_at`, `source_stopped_at` | Timing; fields are optional until their phase succeeds. `source_stopped_at` proves process death, separately from session quiescence. A partial frozen record may lack it and must roll back before retrying. |
| `ws_digest_at_freeze`, `manifest_sha256` | Integrity. |
| `decisions[]`, `stopped_processes[]` | What freeze parked or stopped. |
| `phases[[name, ts]]`, `failed_phase`, `error`, `hint`, `notes[]` | Progress and outcome. |
| `dest_abort_confirmed`, `forced_dest_down` | Rollback authority after the fence. |

### 5.3 Destination record

```
reserved → staged → prepared → starting → verified → live → committed
   │         │         │          │
   └─────────┴─────────┴──────────┴→ aborted      (verified and later can NEVER abort)
reserved | staged | prepared → expired           (TTL GC; removes created paths, salvage rule)
```

Fields:
- `created[{kind: worktree|branch|mirror|file|dir|trust, path|name, repo}]`. This lets abort undo exactly what this import created and nothing else, subject to the runtime-owned trust cleanup limit in §11.6.
- `cwd`, `pane`, `resumed_at`, `size0`, `ws_digest_prepared`.
- `go_delivered_at`, `salvage[]`, `abort_reason`.

### 5.4 Driver lease

- The durable driver job refreshes source driver beat every 20 s with its lease epoch and verified owner identity.
- `move resume <id>` refuses with exit 13, code move_lease_held, while beat is younger than 120 s and the recorded job epoch/service generation still owns the active lease. The service owner process has a verified start identity; the job itself has no PID. Hint: `move wait <id>`.
- `--take-over` overrides the lease when the owner is unreachable or its beat is stale.
- Two concurrent drivers are safe anyway, because of host-side revision/epoch CAS and idempotent phase ops. The lease only keeps logs and progress readable.

---

## 6. Transport

### 6.1 Transfer

- `_move send <id>` on S writes a bounded validated tar stream of the bundle dir to stdout. The driver pipes it into `_move recv <id>` on D.
- `recv` extracts with `filter="data"` into `<id>.partial/`, checks every sha256 and the manifest sha the driver passes, then renames the dir to `<id>/` and transitions to `staged`.
- If either end is the driver itself, that end runs in process. There is no rsync, nothing is written to the driver's disk, and the native stream implementation enforces the same archive/path/hash limits.
- On a sha mismatch or a broken pipe, transfer retries up to 3 times. If it still fails, the move rolls back with exit 10, cause `transient`. This is always safe because D has never started anything.

### 6.2 Classifying remote results

Every remote call returns one of four results:

| Result | Meaning |
|---|---|
| `ok` | Done. |
| `refused` | Definite: nothing was done (CAS lost, illegal transition, precondition failed). |
| `failed` | Definite: the step ran and reported failure. |
| `unknown` | ssh error, timeout or broken pipe. |

- `unknown` is retried with backoff from 2 s to 60 s, for up to `moves.transport_window_s` (600).
- `unknown` never causes a rollback by itself. Only a definite result, or an exhausted window at a point where §15.1 says rolling back is safe, does.

---

## 7. Workspace

### 7.1 Classification

S classifies the workspace at preflight and again at freeze.

| Mode | When | Carries | Lands as | Release on S |
|---|---|---|---|---|
| `git-owned` | A worktree airship created (`start --worktree`, a framework `worktree` cwd, or an earlier move), recorded in unit state and the repo index | Everything uncommitted and untracked | The same branch (§9.2) | The worktree is removed if unchanged since freeze. The branch is deleted only if airship created it and its tip equals `manifest.head`. |
| `git-sole` | Any other git working tree where no other pane or process has its cwd inside, except the unit's own tree | Everything uncommitted and untracked | A new owned worktree on D | **Never touched.** WARN `ws.source_kept`: "~/src/app keeps its N edits; the agent continues on box-b. Don't edit both." |
| `git-shared` | Another pane or process has its cwd inside the checkout | Only files with mtime ≥ unit start − 60 s | A new owned worktree on branch `airship/<unit>` | Never touched. INFO: "carrying N files changed since 10:42; M other changes stay". |
| `dir` | Not a git repo | The whole dir minus the skip set, up to the cap | The same home-relative path if it is free and can be created, else `$AIRSHIP_HOME/workspaces/<unit>` | Never deleted. |
| `none` | cwd is `$HOME`, an ancestor of it, `/`, or a non-repo dir with more than 50k files | Nothing (session only) | D's `$HOME`, or the same home-relative path if it exists | — |

"Other panes" covers both the airship server and every watched tmux server.

### 7.2 What is carried (git modes)

Native moves bundle `HEAD` and the current branch, never `--all`. The complete ancestry
of those tips travels directly between hosts, including unpushed commits. No remote or
push is required. Other branches, tags and stash refs stay on the source.

| Item | Carrier | Verified by |
|---|---|---|
| HEAD and current branch ancestry | `history.bundle` | Bundle SHA-256 and checked-out HEAD |
| Staged changes | `index.patch`, a binary full-index diff from HEAD | Recomputed staged diff SHA-256 |
| Modified, staged and nonignored untracked working files | `files/`, selected by `git status --porcelain=v1 -z --untracked-files=all` | Per-file SHA-256, symlink target and executable mode |
| Deleted working paths | Explicit relative paths in `workspace.json` | Absence of the file and tracked-tree verification |
| Clean tracked files | Bundle only; never duplicated in `files/` | Streaming SHA-256 of actual tracked working bytes, types, executable modes and symlink targets |

Landing checks out the bundled commit in a fresh repository, applies the staged patch to
the index, removes deleted paths, then overlays the changed working files. It verifies HEAD,
the index, the tracked change set, the actual tracked working tree and each carried file against the frozen source. This retains
separate staged and unstaged versions. The native first slice lands detached; shared project
stores, linked worktrees and branch reconciliation are later slices. Existing full-workspace
manifests remain readable, including recovery checkpoints.

The tracked change set uses NUL-delimited `git diff --name-status --no-renames HEAD`
without expanding deleted file contents or depending on Git index stat-cache freshness.
The tracked working fingerprint is independent of Git filters, line-ending normalization and
index stat-cache decisions. It streams at most 10 GiB across 100,000 tracked paths within
30 seconds, checking file identity and metadata around each read. Gitlinks retain their
index identity without reading explicitly left submodule contents. Full manifests without a delta
remain readable. Delta manifests require a valid tracked fingerprint at load and verification;
missing legacy evidence refuses with `ws.tracked_fingerprint` and the remedy to re-run the move
from the source. Destination checkout bytes cannot supply missing source evidence.
Git helpers enforce executable-mode detection even when
source `core.filemode` is false, so mode-only changes enter the carried delta. They disable
optional index locking, hooks and filesystem monitors. Pre-copy follows
the same changed-path selection and never reads ignored file contents. Working-file count
and byte caps apply to the delta, not the clean tracked tree. Assume-unchanged and
skip-worktree index flags refuse `ws.carry_size` before carry; clear those flags and
materialize sparse paths first so Git status cannot hide working edits. Intent-to-add entries
also refuse before freeze; stage them with `git add` or remove their intent with `git reset`.
Checkout transformations refuse nonleavable `ws.carry_size` before freeze: enabled
`core.autocrlf`, disabled `core.symlinks`, or effective filter, text, eol, legacy crlf,
working-tree-encoding or ident attributes, including Git LFS. Normalize the working tree
and disable those transformations before moving. Snapshot repeats these checks before
creating history or payload artifacts. History still uses the bounded
bundle transport; a large history is not a thin bundle in this slice.

### 7.3 Ignored files and generated content

Ignored files are never carried. Build outputs and dependency directories stay behind; the
destination agent rebuilds them. Recognized generated directories (including `node_modules`,
`target`, `.venv`, `build`, `dist`, `vendor` and directories marked by `CACHEDIR.TAG`) are also
excluded from untracked carry even without ignore rules. Files deliberately tracked by Git remain part of the bundled
project tree. The old `moves.carry_ignored` setting does not enable ignored-file transport.

Ignored paths are listed with `git ls-files --others --ignored --exclude-standard -z`,
restricted to the secret-name path patterns to keep generated trees out of the report scan.
Names matching `.env`, `.env.*`, `*.pem`, `*.key`, `.npmrc` or `.netrc` appear as relative
paths only in the `ws.ignored` move report and `workspace.json` delta. Their contents and
symlink targets are never read or copied. The report tells the user to bring required secrets
separately. Staged removals and rename sources are recorded independently as deletions;
their ignored replacements are excluded before any working-content read, including pre-copy.
Landing removes the old tracked path without recreating the ignored replacement.
An ignored-path inspection failure refuses the move rather than silently dropping
the warning.

Non-Git folders retain the bounded copy and generated-directory exclusions. A folder containing
more than one nested `.git` directory or regular `.git` pointer file fails nonleavable
`ws.multiple_repos` at preflight and
again at snapshot: "This folder holds N repositories. Start the unit in one of them, or move a
single project." Repository discovery does not follow symlinks and refuses when its inspection
bound is reached. A single nested repository still follows `ws.nested_repo` handling.
Snapshot and pre-copy share one payload classifier. Git workspace subdirectories refuse
before content inspection; the native snapshot requires the repository workspace root.
Within a repository only Git-selected changed, staged or nonignored untracked paths are
eligible. Nested repository boundaries, including linked worktrees, are never recursively
walked. Explicitly left repositories contribute no payload, and pre-copy conservatively
skips every nested repository. An outer tracked path crossing a new nested boundary refuses.

### 7.4 Caps

| Condition | Level | Text |
|---|---|---|
| Total carried > `moves.warn_carry_mb` (100) | WARN `ws.carry_size` | Lists the five largest paths. |
| Total carried > `moves.max_carry_mb` (500) | FAIL `ws.carry_size` | Same list. Remedy: "add them to `skip` in `.airship/move.json`, or raise moves.max_carry_mb". |
| One changed working file > 10 MiB | FAIL `ws.carry_size` | Reduce the changed file; clean tracked files come from the bundle. |

### 7.5 Refusals and notes

| Check | Level | Notes |
|---|---|---|
| `git.op_in_progress` | FAIL, never leavable | A rebase, merge, cherry-pick, revert, bisect or am is in progress. Remedy: "finish or abort it in <path>, or move after the agent resolves it". |
| `git.conflicts` | FAIL, never leavable | Unmerged paths. |
| `git.index_lock` | WAIT | Held by a live git. |
| `git.submodule_dirty` | FAIL, leavable | Changes or local commits in a submodule. Clean submodules are re-initialized on D. |
| `ws.multiple_repos` | FAIL, never leavable | A non-Git folder contains multiple repositories; start the unit in a single project. |
| `ws.nested_repo` | FAIL, leavable | An untracked nested git repo: "<dir>/ is not carried". |
| `ws.tracked_fingerprint` | FAIL, never leavable | Landing or recovery received a delta without valid tracked-byte evidence; re-run the move from the source. |
| `git.lfs` | FAIL / WARN | FAIL when D lacks git-lfs. WARN for objects that exist only locally, remedy `git lfs push`. D runs `git lfs pull`. |
| `git.stash` | INFO | "N stash entries stay on box-a". The stash belongs to the repo, not the unit. |
| `ws.case_collision` | FAIL | D's filesystem is case-insensitive (probed) and two carried paths differ only in case. The check names both paths. |

---

## 8. Repo resolution and history

The native portable-workspace slice uses the self-contained HEAD/current-branch bundle in
§7.2. Store reuse and thin negotiation below describe the subsequent slices; native moves
do not fetch a remote or require one to carry unpushed work.

### 8.1 Identity

Identity is computed at `start` and `adopt` and stored in unit state. It has two parts:

- **Roots:** `git rev-list --max-parents=0 HEAD`, sorted, at most 3.
- **Remotes:** each remote URL, normalized. Normalizing strips the scheme, user, port, `.git` and trailing `/`, lowercases the host, rewrites scp syntax as `host/path`, and resolves ssh aliases with `ssh -G`. So `git@github.com:you/app.git` becomes `github.com/you/app`.

The remote used is the branch's upstream remote. The default branch comes from `refs/remotes/<r>/HEAD`, never from a literal `main`.

**Host repo index.** `$AIRSHIP_HOME/repos.json` maps identity to local paths. `start`, `adopt` and `prepare` write it automatically, and nobody edits it by hand.

### 8.2 D's object store (later slice)

D takes the first match. The result is reported in the check `dest.repo`.

1. Config `hosts.<id>.repos["<normalized url>"]`.
2. A hit in the repo index.
3. The same home-relative path, if it is a repo with a matching identity.
4. An existing airship mirror at `$AIRSHIP_HOME/repos/<host>/<owner>/<repo>.git`.
5. **A new mirror:**
   - If D can reach the remote, `git clone --bare <remote>`. The reachability probe is `GIT_TERMINAL_PROMPT=0 GIT_SSH_COMMAND='ssh -o BatchMode=yes' git ls-remote --exit-code <url> HEAD`, with a 15 s timeout, cached 10 min.
   - Otherwise `git init --bare` plus `remote add origin <source url>`, and the history arrives as a full bundle. WARN `dest.repo`: "box-b can't reach the remote; the agent's pushes will fail until it can".

D only adds a linked worktree under `$AIRSHIP_HOME/worktrees` to a user's clone. An explicit `--workspace` imports into a new or empty separate destination folder. D never checks anything out in a user's nonempty working tree.

### 8.3 "Have" negotiation (later slice)

1. `check-dest` runs a bounded `git fetch` on the resolved store (120 s; skipped when the remote is unreachable). It returns `have`: up to 200 tips taken from HEAD, local branches and remote-tracking refs.
2. S builds `git bundle create commits.bundle HEAD --not <have ∩ objects S has>`. If HEAD is already in `have`, no bundle is needed.
3. D fetches the bundle into `refs/airship/moves/<id>` and runs `worktree add` from it. Finalize deletes that ref.
4. Preflight estimates the bundle size with `git rev-list --objects --disk-usage`:
   - a thin bundle is INFO;
   - a full bundle over 100 MB is WARN;
   - anything over `moves.max_history_mb` (2000) is FAIL, remedy "give box-b access to the remote, or push the branch".
5. Moving back to the original host needs nothing pushed.

### 8.4 Repo move config is read at base

`.airship/move.json` (§19) is read with `git show <base>:.airship/move.json`. Base is the merge-base with the upstream, or failing that the default branch. It is never read from the working tree, so an agent cannot change what runs on D.

- With no remote, it is read from `HEAD:`, with WARN `ws.repo_config`.
- Blocker `command` entries also need the repo to be trusted on the host that runs them (`airship repo trust`; see [frameworks.md](frameworks.md) §3.4). An untrusted repo's executables are skipped, with WARN `ws.repo_config` and the trust command as the remedy. Trust is the only switch; there is no per-host config key for it. Moves never execute `.airship/rehydrate`; that file belongs to the separate runner `_rehydrate` contract.

---

## 9. Landing and path mapping

### 9.1 Path

`move` and `move check` accept `--workspace PATH` for a separate destination checkout.
The destination service expands `~/` against its own home and canonicalizes existing ancestors,
including system temporary-directory aliases. Explicit paths must be below the destination user
home or a temporary root; roots themselves, hidden directories, the home Library directory,
Airship state and its ancestors, traversal, files and symlinks are refused. A nonempty folder,
including an existing clone, fails nonleavable `dest.path` with a remedy to choose a new empty
folder or the managed checkout. Folder validation has no filesystem write effects. Prepare rechecks,
creates missing directories and persists the canonical folder path and device/inode in the move's
owned artifacts before import. A repeated prepare accepts a populated folder only with matching
ownership and verified carried contents; replacement or changed contents refuse. Launch uses the
same immutable request path. Existing working trees and the exact native session ID are preserved.
The native managed fallback remains the move-owned workspace when this option is omitted.

Import checks out and overlays into a private temporary sibling, verifies the complete result,
then renames verified top-level entries into the owned empty destination without replacement.
The destination inode stays stable for its ownership and trust receipts. A preparation or
verification refusal removes the private staging tree and leaves the destination empty.
Late destination occupancy is preserved and refuses publication. Publication errors roll back
only entries already renamed by that attempt and retain staging evidence; a process interruption
during publication requires recovery verification and never establishes successful preparation.
Every carried or bundle-derived working symlink is resolved component by component using
directory descriptors without following directory symlinks implicitly. Resolution expands at
most 40 links and 4096 components, rejects absolute targets, escapes and cycles, and checks
the resolved result during verification. Dangling targets must also stay within the workspace.


- **Git modes** land at `$AIRSHIP_HOME/worktrees/<repo-name>/<unit>`. Under the same username this is the same absolute path on every host, so usually no path map is needed.
- An existing path is reused only when it is a clean worktree that D's index records as created by an earlier move of this unit. Otherwise FAIL `dest.path`: "path taken by something airship didn't create".
- The monorepo subdirectory (`rel`) is preserved. A unit that ran in `web/` resumes in `<worktree>/web`.
- **Path map.** `map_path` rewrites the workspace root first, then the home prefix (`from_env.home` → D's `$HOME`). It is used for the cwd, for the argv of restarted command units, for symlink targets under home, and for the resume prompt. Transcripts are never rewritten. The prompt mentions paths only when they actually differ.

### 9.2 Branches

The rule: never reset, never fail.

| Situation on D | Action |
|---|---|
| Branch absent | `worktree add -b <branch>` |
| Present, not checked out, tip is an ancestor of `head` | Fast-forward |
| Present but diverged, or checked out in another worktree | Land on `airship/<unit>/<branch>`. WARN `dest.branch`. The resume prompt says: "push with `git push <remote> airship/<unit>/<branch>:<branch>`". |
| The default branch, a detached HEAD, or `git-shared` mode | Land on `airship/<unit>` (INFO) |

`created[]` records each worktree, branch and mirror the import made.

---

## 10. Dependencies

Moves do not detect or install dependencies; the destination agent handles missing dependencies.
Preflight does not scan the workspace for lockfiles, the snapshot records no dependency plan and
D runs no install jobs before go. Dependency directories that the carry rules skip stay behind.
`plan.deps` and `manifest.deps` stay in the `airship/v1` schemas as compatibility-only fields
and are omitted. Retained `rehydrate` configuration and `moves.install_timeout_s` have no
move-time effect. Moves invoke neither the `move.rehydrate` hook nor `.airship/rehydrate`.
An explicit `airship _rehydrate <dir>` call by a framework runner remains a separate dependency
setup operation, with its own runner authority, configuration and receipts (frameworks.md).

### 10.1 Toolchains

Version pins (`.nvmrc`, `.node-version`, `.python-version`, `engines`, `packageManager`) are
compared between S and D. A mismatch is a WARN (`dest.toolchain`).

### 10.2 Disk check on D

D needs `moves.disk_floor_gb` (5) + 3 × the bundle size.

---

## 11. Sessions

### 11.1 Adapter contract

Core never branches on a runtime name. Each runtime adapter provides these `Runtime` methods; the signatures are owned by [runtimes.md](runtimes.md) §2 and §12:

```
caps.idle_resume: bool                                      # resumes with no prompt, idle at the input box
session_ref(unit, pv) -> SessionRef{id | None, files[], bytes, open_by[pids], runtime_version}
session_quiescent(ref) -> "" | reason
export_session(ref, out_dir) -> {runtime, id, files[], index_line?}   # opaque bytes, read-only on S
import_session(blob, bundle_dir, dest_cwd) -> created[]
carry_strategy(ref, dest_facts) -> ("resume" | "handoff" | "fresh", reason)
resume(spec)                                                # built on D from spec + D's policy
                                                            # (core.units.start with resume_id, prompt=None)
verify_resumed(pv, session_id, t0, size0) -> "" | reason
verify_session_files(blob, dest_cwd) -> "" | reason         # held runner units (§4.3)
blocking_screens: {login: [re], trust: [re], picker: [re], permission: [re]}   # fixtures per CLI version
interrupt(server, pane)                                     # Esc, then wait 4 s
```

Whether a unit is resumed or restarted is not a runtime capability: it follows the process kind and `on_move` (§11.4).

### 11.2 Claude Code

- **Session id** (always exact):
  - launched units get `--session-id` at launch, and hook state confirms it;
  - adopted units take `sessionId` from the live pid's `~/.claude/sessions/<pid>.json`;
  - the config root is `$CLAUDE_CONFIG_DIR` or `~/.claude`, read from each host's login-shell environment.
- **Carried:**
  - `projects/<slug>/<sid>.jsonl` plus its sidecar dir `<sid>/`;
  - `todos/<sid>-*.json`;
  - `file-history/<sid>/` when it is ≤ 50 MB, which keeps `/rewind` working.

  Session sidecar symlinks are not carried in v1. Preflight reports `session.sidecars` WARN with every omitted link and the remedy to replace links with regular files before retrying. `--strict` makes this a failure.

  These land in **D's** slug, `slug(realpath(dest_cwd))`: every non-alphanumeric character becomes `-`. Version fixtures cover the `/tmp` → `/private/tmp` symlink and long paths. Project memory is not carried (INFO).
- **Resume:** `claude --resume <sid> --settings <D per-session hooks> --append-system-prompt-file <D brief> [--model M] [--effort E] [D permission flags]`, with no prompt. The settings and brief are regenerated on D.
- **Verify** passes when D's SessionStart hook reports `source=resume` with `session_id == sid`. The fallback check is the new pid's `sessions/<pid>.json`. It fails at once on a new session id, "No conversation found", or a login screen.
- **Quiescent** when no live pid's `sessions/*.json` names the session, `claude agents --json` (if the CLI version has it) does not list it, no process holds the transcript open, and its size and mtime are stable for 2 s.

### 11.3 Codex

- **Session id** (exact; never guessed):
  - Read the rollouts the codex process holds open (lsof on macOS, `/proc/<pid>/fd` on Linux).
  - Pick the one whose first-line `session_meta` has `thread_source != "subagent"` and `cwd ==` the unit's cwd.
  - The tick records the id into unit state once it is found.
  - If no candidate matches exactly: FAIL `session.id`, remedy "send it a first prompt, then retry".
- **Carried:**
  - The rollout `.jsonl` **or `.jsonl.zst`**, as opaque bytes, at the **same relative path** under D's `$CODEX_HOME/sessions`.
  - Every sub-agent rollout whose `parent_thread_id == id`.
  - Its `session_index.jsonl` line, appended on D if missing.
  - Codex's sqlite stores are never touched.
- **Strategy:**
  - `resume` when the rollout file exists.
  - `handoff` (WARN) only when the adapter knows the session can't resume on D: the history exists only in the thread store with no rollout, or D's codex is below the adapter's resume `min_version`.
  - If D's codex is older than S's: WARN, "verify rolls back if it can't load the session".
- **Resume (TUI):** `codex [-m M] -c model_reasoning_effort=E [-c model_context_window=… -c model_auto_compact_token_limit=…] -c check_for_update_on_startup=false -c tui.resume_cwd="current" [D permission flags] resume <id>`, with no prompt. The window values are sized from D's roster, and `developer_instructions` is regenerated on D.
- **Resume (exec):** `airship exec` resumes it after the exec hold with `codex exec resume <id> "<continuation>" < /dev/null`.
- **Verify** passes when the new process holds the rollout or `thread-writer-locks/<id>.lock` open (if the CLI version has it) and the unit is ready for input. It fails at once on the "resume" cwd picker, the folder-trust prompt, or a login screen.
- **Quiescent** when no process holds the rollout or the thread-writer lock, `codex agents` (if the CLI version has it) shows no app-server daemon driving the thread, and its size and mtime are stable for 2 s.

### 11.4 Stub, runner and command units

- **stub** implements every method with plain files. CI and `tour` use it.
- **`on_move`.** Framework roles may declare `on_move: resume | restart | refuse` (see [frameworks.md](frameworks.md)):
  - `resume` (the default for TUI units) resumes the session as above.
  - `restart` (the default for runner and command units) re-runs the recorded runner or argv in the carried workspace, with paths and env mapped and `AIRSHIP_RESUME=1` set. The unit dir travels, so the runner skips completed steps (`runner.json`). Every `exec.json` key with an unfinished session has its session carried by the adapter, and that key resumes after the exec hold.
  - `refuse` makes the check `unit.on_move` FAIL.
- **Runner verify:** the runner pid is alive and has reached the exec hold (`exec.json.held_at` is after `resumed_at`), and `verify_session_files` passes for every carried exec session. A runner that never calls `airship exec` (a command unit) is verified by the carried workspace digest alone, and starts at `go`.
- **Finished during quiesce.** If a unit exits normally while the move waits for it, the move ends with outcome `finished` and exit 0. Nothing is carried, and the reservation is released.

### 11.5 Handoff strategy

Handoff is loud and is chosen only at preflight.

1. Before freeze, the live unit receives core's built-in handoff request (the refresh machinery, see [runtimes.md](runtimes.md) §9) through the ready gate.
2. airship waits up to 5 min for idle, then carries `handoff.md` and attaches the old transcript.
3. D starts a **fresh** session from the same spec, with a prompt that contains the handoff and the transcript path.
4. Preflight shows WARN `session.strategy`, and the moved row shows "continued from handoff".

`--carry resume` forces an exact resume and turns that WARN into a FAIL. `--carry handoff` forces handoff.

If an exact resume fails at verify, the move rolls back (exit 10) with the hint "retry with `--carry handoff`". It never falls back silently.

### 11.6 Permission policy: D's wins

The unit resumes under **D's** permission mode (`ask`, `auto` or `unattended`; defined in [config.md](config.md) §6). The adapter on D builds the flags. The source's argv is never copied.

| Source → destination | Level | Text |
|---|---|---|
| Same mode | PASS | — |
| D stricter, TUI unit | WARN `dest.permissions` | "box-a uses Full Access; box-b Asks first. This agent will stop at permission prompts and show in Needs you." |
| D stricter, headless lane | WARN `dest.permissions` | "Commands outside box-b's sandbox will be denied and listed in the lane's result." |
| D looser | INFO `dest.permissions` | "box-b uses Full Access: the agent will run tools without asking." |
| Role `requires_unattended: "required"`, D not Full Access | FAIL `dest.permissions` | Remedy: change box-b's mode, or choose another host. |
| Role `requires_unattended: "recommended"`, D not Full Access | WARN `dest.permissions` | — |

- The check's `command` is `["airship","host","set","box-b","--permissions","unattended","--confirm","unattended box-b"]` with `"operator_only": true`. An agent sees the command but cannot run it.
- At verify, a `permission` dialog passes with a WARN. Login and unresolved trust dialogs fail verify.
- Claude's folder trust for the D worktree is pre-accepted, because airship created that directory. The entry is recorded in `created[]` (kind `trust`).
- Trust is inspected during preflight and its authority prepared under the destination reservation
  before source freeze. Only the exact directory exclusively created by this import qualifies; its device and
  inode are retained and rechecked. An existing empty folder must already have native trust.
  Missing explicit landing paths qualify once the import creates them. No parent or home is added.
- Claude preparation journals the prior flag and publication identity before the atomic config
  replacement. The destination report and prepare evidence carry `created[]` (kind `trust`) only
  for additions this import owns. Existing trust is left alone. Abort, rollback and reservation
  expiry remove only owned additions, preserving concurrent unrelated config edits. A config
  ownership, write or unresolved publication failure refuses preparation before freeze.
  Recovery never infers non-publication from the flag matching its prior value. A matching
  publication inode retains ownership and any later revocation refuses preparation without a
  config write. Otherwise an incomplete publication remains unknown, with its journal retained;
  only a durable receipt proving no replacement occurred permits retry. Legacy inferred skips
  are not such receipts. A later-phase recovery failure retains the same restriction.
  Revocation durably closes trust preparation for that import. Cleanup also closes preparation
  before inspecting or removing additions, independently of the later terminal Move commit.
  A service restart between cleanup and abort cannot prepare the same import again. Older
  removal markers also close preparation; they never prove permission to publish again.
  Cleanup remains idempotent and retains the publication journal and prior-value evidence.
- Codex records its own trust decision through its native dialog. Launch configuration overrides
  are not proof of folder trust and are not used by Move. During destination verification, the
  adapter must read the complete displayed path, including wrapped lines, canonicalize it and
  match the exact import-created directory. The accept option must already be selected. The
  shared control path journals at most one Enter before input, with the destination Move step,
  driver, lease, revision, policy, conversation, process and pane fences. Every observation and
  the final key gate recheck ownership and directory identity. A different, incomplete or
  unreadable path or changed selection receives no key. An incomplete trust frame is reread
  for at most ten seconds with all ownership and exact-path checks; expiry fails verify.
  A trust dialog appearing between acceptance inspection and native verification returns to
  that same bounded inspection. Login, picker and other dialogs still fail immediately.
  Native session verification runs strictly after the dialog closes.
  An optimistic revision conflict rejecting the key-intent transaction has no effect. The
  service rereads the observation, path and every authority fence within the original bounded
  control deadline before retrying that transaction. Once any key intent is durable, it is
  never retried as a new input, including when a later revision supersedes its authority.
- The runtime-dialog intent is recorded in `created[]` as `kind: trust`, with its exact path,
  control receipt and unknown or confirmed outcome. Restart or retry never replays the key.
  Airship does not write Codex configuration. Airship has no supported safe runtime command to
  remove that saved entry, so abort and rollback retain it and report `cleanup: runtime_owned`.
  The entry grants trust only to the recorded path; once that path no longer exists it is inert.
  Retained recovery workspaces keep that trust until the user removes the runtime entry. This
  is the runtime-dialog exception to automatic trust cleanup; prior entries remain untouched.


### 11.7 Models and context

| How the unit's model was set | On D |
|---|---|
| `explicit` | Kept. If D's runtime has a roster (Codex) and the model isn't in it: WARN `session.model`, "not in box-b's codex roster; launching anyway". If the CLI rejects it, verify fails and the move rolls back with hint `--model <m>`. A model is never silently swapped. |
| `tier:<t>` | Re-resolved against D's config and roster. A different result is a WARN that names both models. |
| `default` | D's configured default for that runtime and role, or the runtime's own default (INFO, names the result). |

- `--model`, `--effort` and `--ctx-limit` on `move` override these.
- Effort is validated against the D model's supported efforts.
- `ctx_limit` travels in unit state:
  - a limit that was set explicitly is kept, and validated against D's window range (FAIL `session.ctx_limit` with the valid range when it is out of range);
  - a derived or default limit is re-derived on D (INFO when it changes).
  - derived policies retain their percentage and source through launch and rollback; a new `--ctx-limit` replaces the carried policy. A model that lands as the same id and provider on D, whether explicit or re-resolved from a tier, carries its exact-session window observation. A different or overridden model discards it.
- The report and the resume prompt name the model actually used.

---

Move admission retries a rejected source reservation revision conflict within thirty seconds.
Each retry reruns preflight, caller verification and every reservation fence using the same
request key. Only a rejected transaction can retry; once the source record exists, destination
reservation and recovery retain their ordinary idempotency rules. Continued conflicts return
`busy` before any Move is admitted.

## 12. Freeze safety and blockers

### 12.1 Process classes

`check-source` classifies the unit's processes, and freeze re-runs the classification.

| Class | Detection | Action |
|---|---|---|
| **Hard wait** (holds even with `--when now`) | Any of: an adapter dialog; a refresh phase in unit state; a `git` process in the tree; a match for the irreversible-command regex in the tree (the runtime's own process is never matched, because its argv carries the prompt); a framework busy probe that answers busy; `git.index_lock` | WAIT |
| **Not idle** | Adapter activity | `--when idle` (default) waits up to `moves.idle_wait_s` (14400). `--when now` calls `interrupt()`, waits 4 s, then freezes. |
| **Declared blocker** | Repo or framework blockers (§19) | FAIL, or WAIT with `--after-blockers` |
| **Shared stack** | A process in the tree runs `docker compose … up` for a project whose `working_dir` label is outside the workspace (checked only if docker answers within 5 s) | FAIL, or WAIT with `--after-blockers` |
| **In-flight children** (`now`) | Live children of the runtime process | Killed. Listed as "interrupted: pytest -x". |
| **Background services** | Descendants still alive at idle, plus LISTEN ports (`lsof -iTCP -sTCP:LISTEN`; on Linux `/proc/net/tcp` plus an fd map) | Stopped and listed in the prompt. The ports are bind-tested on D: WARN if busy, naming the owner. |
| **Strays in an owned worktree** | Same-uid processes outside the tree whose cwd is inside the worktree | WARN listing them, then killed (by tree and cwd, never by name). The driver's own lineage is excluded. |
| **Strays in an unowned checkout** | Same | Never killed. WARN: "pid N (node server.js) keeps running in ~/src/app". |
| **Owned containers** | A compose project whose `working_dir` is inside the workspace | Left running. WARN with `docker compose -p P stop`. Release keeps the worktree while a running container bind-mounts it. Containers are never started on D, never brought `down`, and their volumes are never touched. |

The **irreversible-command regex** (`freeze.IRREVERSIBLE`, replaceable) matches:
- `git (push|commit|rebase|merge|am)`;
- `gh pr (merge|create)`, `glab mr merge`;
- `(npm|pnpm|yarn|bun|cargo) publish`, `twine upload`, `docker push`;
- `terraform (apply|destroy)`, `pulumi up`;
- `kubectl (apply|delete|rollout)`, `helm (install|upgrade)`.

### 12.2 Freeze sequence

Current unsent composer text is a hard wait, including multiline text below an empty first line.
It retains the source and reports that Move is waiting for unsent text in the runtime input box.
Move uses delivery's adapter composer extraction over the complete styled frame: dim placeholders
and recognized native status and shortcut footers are empty; undimmed input remains a draft even
when it matches the placeholder. Drafts return `draft_in_input` with exit 5 and preflight WAIT;
detected screen dialogs return `dialog_open` with the same wait classification.
Authenticated turn-end evidence and `--when now` do not override this draft check.

1. Fast re-check of D: reachable, capacity including its own reservation, disk, runtime login. If this fails the move is cancelled with exit 3, 6 or 7, and nothing has been touched.
2. Set `remain-on-exit on` on the unit's pane.
3. Identify the runtime tree using the live pane PID, ignoring stale process identities in saved specs. Adapter observations and session selection see only this pane's subtree. If the runtime tree cannot be identified, refuse with `preflight_failed`, naming the unit, saying the source unit is untouched and still running, and giving a remedy.
4. Kill the process tree, plus any cwd strays in an owned worktree. Confirm `pane_dead` (except for adopted enclosing shells) and that every pid is gone, then re-scan cwds. Record `source_stopped_at` as the process-stop proof.
5. Run `session_quiescent()`. Only a verified process with a session file open for writing is another runtime session writer; a reader (a transcript follower, an editor, `tail -f`) never is. This writer is distinct from the durable move driver job. Verify descriptor access mode and any native session-lock owner; unknown writer evidence fails closed rather than treating every open descriptor as a writer. A failure here rolls back (exit 10) with, e.g., "session is also driven by pid X (codex app-server); stop it there first".
6. Snapshot only with both proofs. D's `recv` and `prepare` refuse any manifest without `source_stopped_at`. A resumed frozen export rechecks process death and session quiescence; a missing stop proof returns `preflight_failed` with a rollback command, never an internal error.

The kill set excludes the host service, controller/client ancestry and verified transport helpers. A durable driver job has no independent PID or process group; derive runtime termination only from the verified unit subtree and permitted cwd strays, never from service process-group membership.

**Adopted in-place units** (on a watched server; see [tmux-and-decisions.md](tmux-and-decisions.md) §2.6) can be moved (INFO `unit.adopted`). Freeze kills only the agent's process tree, never the user's pane or shell. On release, airship removes its pane options and never types into the user's shell. On rollback, the unit comes back as a managed unit on the airship server, resumed from `spec`.

An adopted unit needs an identifiable runtime tree and an exact resumable session with a transcript. `move check` emits FAIL `unit.adopted` with a reparent remedy when these are unavailable. Disabled refresh, inbox and automatic restart capabilities do not by themselves prevent a safe move. Waiting for idle never substitutes for stopping the runtime process: the input box can be idle while the process remains alive.

Failures before the stop keep the original source process and state. Failures after the stop restart the source from its saved spec and session. Both retain the reason and remedy in move rows and the unit's move fields for ten minutes, including a failed pre-freeze cancellation. These rows use the existing `rolled_back` attention state; the authoritative source record remains `cancelled` when nothing was stopped. `ls` text shows the failure reason alongside the source activity. Move outcome errors include the original failure message and remedy.

### 12.3 The lease

`lease` writes `move = {id, role, phase}` into the SQLite unit record in the unit lease transaction, and mirrors it to the pane option `@airship_move=<id>` (tag names: [tmux-and-decisions.md](tmux-and-decisions.md) §2.3).

| Actor | While the unit is leased |
|---|---|
| `send`, `stop`, `restart`, `refresh`, `close`, `rename`, `set`, `lane stop`, `reap` | Exit 5, code `unit_moving`. The hint names the move id and `move cancel` / `move rollback`. |
| Sweep / dead-pane collection | Skips the unit. A frozen pane is never swept. |
| Tick restart, nudges, framework tick checks | Skipped ("moving (mv-…)"). After a reboot, a leased orchestrator is not restarted. |
| Clear job | Re-checks the durable unit lease/revision immediately before `/clear`; if leased it clears refresh phase without sending input. |
| Stop hook (context-limit block) | Does not block for a handoff. |
| UserPromptSubmit / ordinary Stop | Verified current-launch events commit `state=working` / `state=idle` on either side, including while leased, so --when idle observes turn end. No handoff, restart, queued input or framework action is triggered. |
| SessionEnd / Stop fired by the freeze kill | Expected freeze-phase/launch evidence records state=frozen without restart or handoff. A late ordinary Stop cannot undo the frozen lease phase; hooks alone are not process-death proof. |
| D before `committed` | The tick doesn't restart or nudge it. SessionStart injects no handoff, because the prompt arrives in `go`. |

A source reboot is harmless. The lease is on disk, and rollback recreates the unit from `spec` with `resume_id`, not from the dead pane.

Observation continues while leased. A lost turn-end hook or native event does not permanently hold
quiesce: the adapter reconciles stale working through the complete-source and idle-composer proof
in runtimes.md §6.1. Move uses that current observation before historical hook state and rechecks the
current screen for busy, compacting, dialog and unsent-draft barriers. Cancel releases the lease;
ordinary queued delivery uses the same reconciled readiness and preserves the native launch.

### 12.4 Decisions

This applies to orchestrators and any unit with the `inbox` capability.

1. **At freeze**, the open decisions the unit owns, and answered-but-undelivered ones, get `status: "moving"` plus `moving_from_status`. They are copied into the bundle under `decisions/`.
2. **On S** the inbox shows them greyed out: "moving with planner → box-b".
3. **During the move**, `answer` on a `moving` decision exits 5, code `decision_moving`. The app queues the answer and retries it after the move, so an answer is never lost and is still delivered verbatim.
4. **On D**, `prepare` writes the decisions as `moving`, which makes them undeliverable. `go` restores their original status, and delivery proceeds normally.
5. **Release** deletes S's copies. **Rollback** restores their original status on S.
6. Decisions filed with `ask --as` belong to no unit and are untouched.

### 12.5 Reservations

- `reserve` runs in D's placement/reservation transaction. It counts live units plus unexpired reservations against slots, heavy slots, `accepts` and the memory floor.
- `start --host auto`, `lane`, `--to auto` and evacuate planning all count reservations.
- The driver renews the reservation's TTL at every phase.

### 12.6 Speed

A move is an everyday action and must feel like one. These targets are acceptance criteria for the native port (Gate 3), measured end to end with a synthetic runtime over an established LAN service bridge and a dir or git workspace under 50 MB to carry. Each budget is p95:

| Stage | Budget |
|---|---|
| Preflight (`move check`) | 5 s |
| Turn end recorded → freeze starts | 2 s |
| Freeze → D verified and live | 15 s |

Rules that make the budget reachable:
- **Turn end, not full idle.** `--when idle` freezes at the first verified turn end or reconciled idle observation (§12.3). Background children, subagents and watchers never hold a move merely by remaining alive; they are stopped/listed in the resume prompt (§12.1). Current busy, compacting, dialog, irreversible-child/git and other hard waits still hold, even under --when now.
- **Pre-copy.** After successful preflight/reservation, while S waits for turn end, its durable export job stages workspace/session bytes provisionally on D over the bounded bulk channel. This content staging is not authoritative recv/prepare: it has no final manifest/stop proof, creates no live unit and grants no destination start/fence authority. At freeze, stop the verified unit runtime tree, establish both process-death and writer-only session-quiescence proofs, and publish the final manifest/digests; transfer only changed/new bytes, apply deletions and revalidate all retained pre-copied content against that manifest. Ordinary recv/prepare still refuse a final manifest without source_stopped_at. Interrupted pre-copy never releases source data or bypasses archive/path/hash checks.
- **Say why.** Every waiting pass transactionally records wait_reason on the source record with its revision/event; ls/status expose optional move.wait_reason. Text ls shows `moving → D (waiting: <reason>)`. Do not infer a wait from a stale driver PID or leave an old reason after phase advance.
- **Fail fast.** Persist the failed pre-freeze export job as terminal. Later host op calls, service restart, tick or recovery never respawn that job; the durable driver ends the move with its original error/remedy, leaves the still-running source untouched and retains the existing cancellation/attention record. A new deliberate move requires a new intent. --when now interrupts once under an attempt receipt; uncertainty cannot trigger another interrupt.
- **Context fits.** When observed session context already holds at least the landing ctx_limit, session.ctx_limit is WARN with an explicit --ctx-limit remedy, never a silent handoff on arrival. Preserve the exact-session window observation when landing model ID and provider are unchanged (§11.7); discard/rederive it when changed. Out-of-range explicit limits still fail range validation.

G3-MOVE-SPEED in testing.md is owned by moves-repositories at Gate 3. The frozen Python reference is not evidence that these native budgets, pre-copy, wait_reason or context-fit requirements pass; measure them without weakening freeze, hard-wait or commit-point guarantees.

---

## 13. Resume prompt

Delivered once, in `go`. `go_delivered_at` makes delivery idempotent. Each line appears only when it applies:

- Moved from box-a to box-b, and when.
- The work is intact: branch at `<sha12>`, with staged, unstaged and untracked changes carried. Or: "you now have your own worktree".
- "Your last turn was interrupted; re-run that step" (`--when now`), or "These processes were stopped: pnpm dev (port 3000), pytest".
- The last completed step (Codex: the newest `agent_message`; Claude: the last assistant text).
- Paths, only when they differ: "Paths changed: <old root> is now <new root>, and <old home>/ is now <new home>/."
- The branch rename and the push hint.
- Items left behind (`--leave`) and files over the size cap.
- Compose services still running on box-a.
- The model, if it changed.
- The framework's `resume_note`.
- The operator's `--note`.
- For orchestrators: "Your lanes did not move; your open decisions moved with you."

Runner units receive the same text as the continuation for their resumed `airship exec` key.

The rollback prompt reads: "A move to box-b failed at <phase> (<reason>); you're still on box-a with your work untouched." It then adds the remedy line.

---

## 14. Release, abort, rollback, retention

**Release (S)**
1. Archive a history record "moved → box-b", with the session id and move id.
2. Kill the frozen tmux session. An adopted in-place pane is handled as in §12.2.
3. Delete the parked decision copies.
4. For `git-owned` workspaces only:
   1. Re-hash against `ws_digest_at_freeze`.
   2. Write the backup ref `refs/airship/moves/<id>` at HEAD, so unpushed commits survive even if D dies.
   3. If the worktree is unchanged and no running container mounts it, run `git worktree remove`. Then delete the branch only if airship created it, its tip equals `manifest.head`, it is not the default branch, and it is checked out nowhere.
   4. If the worktree changed, keep it and add the note "worktree kept: changed since freeze". Release still succeeds.
5. Move the bundle to `moves/retained/<id>/`.
6. Never delete the session transcript on S.

**Abort (D)**
1. CAS to `aborted`, which wins against a late `start` (both take the per-move revision/epoch CAS).
2. If a pane exists, kill it and confirm it is dead.
3. Re-hash the worktree against `ws_digest_prepared`. If it differs, rename it to `…-salvage-<id>` and report it.
4. Remove everything in `created[]`: worktree, branch, mirror (only if this move created it), session files, owned trust entries, and the unit dir. Runtime-owned trust entries retain the explicit cleanup limit in §11.6.

**Rollback (S)**
- Needs `dest_abort_confirmed`, except before the fence (D has never run anything) and with `--dest-down`.
- Restart the unit with `core.units.start(spec, resume_id=sid, prompt=<rollback prompt>)` under **S's** permission mode.
- Restore decisions, clear the lease, and set `@airship_move_failed=<id>`, which status shows for 10 min.

**Retention**
- Retained bundles and backup refs are kept for `moves.retain_days` (7). The tick removes them after that.
- `move show <id>` prints exact recovery commands: `git fetch <bundle> …`, `git apply …`, and the session file path.

---

## 15. Crash recovery

### 15.1 Resume decision table

`move resume` always re-reads both records and takes the next action from this table. "Anomaly" means: change nothing and send an urgent notification.

| S \ D | none / reserved | staged / prepared | starting | verified / live | committed | aborted / expired | **D unreachable** |
|---|---|---|---|---|---|---|---|
| leased / quiescing | continue export | anomaly | anomaly | anomaly | anomaly | cancel → 5 | continue; at freeze, retry D for the window, then cancel → 7 |
| frozen / snapshotted | snapshot → transfer → prepare | prepare (idempotent) → fence | anomaly → abort D (confirm) → rollback → 10 | anomaly | anomaly | rollback → 10 | retry for the window, then **roll back locally → 10**. Safe: D cannot start without the fence. |
| committing | `_move abort` on D (CAS that beats a late start) → rollback → 10 | start | wait for D's job | release | release → finalize | rollback → 10 | retry for the window, then **exit 11** |
| released | finalize | anomaly | anomaly | finalize | done → 0 | anomaly (urgent) | done locally → 0 with a note; the tick finalizes later |
| rolled_back | abort D (cleanup) | abort D | abort D (confirm) | only after `--dest-down`: two copies → reconciliation (§15.3) | anomaly | done | done; D's GC cleans up |
| cancelled | release the reservation | — | — | — | — | — | done |

**S unreachable after freeze and before the fence.** The driver aborts D's copy and exits 11. `details.self_heal_at` says when S's own tick will roll it back (§15.2).

### 15.2 Tick duties

Each host's tick ([tmux-and-decisions.md](tmux-and-decisions.md) §4) does the following for moves:

1. **Driver host.** For each nonterminal durable driver job whose verified owner is gone and lease epoch can be acquired, it schedules the existing move resume operation. This is controlled by `moves.auto_resume` (default on). The app triggers a tick when it sees the laptop wake.
2. **Source host.**
   - A record frozen **before the fence** (`frozen` or `snapshotted`) whose driver beat is older than `moves.self_heal_min` (30) **rolls itself back** under the source transaction and notifies. This is safe because the fence CAS takes the same revision/epoch CAS: a late driver gets "refused: rolled back" and aborts D.
   - A `committing` record with a stale beat only notifies, giving the exact command `airship move resume <id> --take-over`. If the inventory lets it reach D, it also attempts that resume itself.
3. **Destination host.** It expires `reserved`, `staged` and `prepared` records older than `moves.reservation_ttl_s` (7200), applying the salvage rule.
4. **Retention.** It removes retained bundles and backup refs older than `moves.retain_days`.

### 15.3 Forced rollback and reconciliation

`move rollback <id> --dest-down=<host>` is for when D is known to be off or gone. It is operator-only.

If that host later reports `verified` or `live` for the move, two copies exist. airship kills neither. It files a decision with the core asker `{"kind": "core", "label": "moves"}`: "planner runs on both box-a (forced rollback) and box-b. Keep which?", with options "Keep box-a" and "Keep box-b". When the operator answers, the tick stops the losing copy after taking a salvage snapshot of its workspace.

The source commits the forced-down host and the destination losing-copy fence before restarting
from retained source state. This authority does not require a destination abort receipt and
survives service restart. It cannot apply after source release or to a different destination.
On the next authenticated move contact the destination persists quarantine and a unit lease
before accepting further work: no launch, input, runner step or unresolved move effect may replay.
An existing live process is preserved pending the decision above. A prepared copy remains
quarantined without starting. No workspace or transcript is deleted or silently merged.
The reconciliation answer is durable; the losing host takes a salvage snapshot before stopping
its verified launch. The destination can be kept only after receipt of the source's salvage and
confirmed stop. Losing workspaces, transcripts and salvage are retained; ordinary retained-bundle
GC does not remove them. Repeated contact and tick recovery reuse the same decision and outcome.

### 15.4 Durable driver and process protection

- The driver is a durable service job, not a unit process or an independently killable driver PID. `move` runs independently of the following CLI; logs are redacted and bounded at moves/<id>.drive.log. CLI disconnect never owns or cancels unit processes.
- The foreground command only follows committed service move events. Ctrl-C detaches it with the message: "move continues; `airship move cancel <id>` stops it before freeze".
- When `AIRSHIP_UNIT` equals the target (an orchestrator moving itself), `--detach` is forced (INFO `unit.self`).
- The app holds an idle-sleep assertion during `freeze`, `snapshot` and `transfer`.

---

## 16. Evacuate

1. `_move units` on the source lists movable units: alive, not leased, `on_move != refuse`. Orchestrators are included only with `--include-orchestrators`.
2. `move check --to all` runs for each unit. The source checks are shared.
3. `plan_evacuation` is pure:
   - heavy units first, then by name;
   - each unit goes to the best passing host by core placement over the candidates. The candidates are the `--to` list, or else every host with `evacuate_target != false`, never the source;
   - it **reserves as it plans**, so two units never plan into one slot;
   - units with owned containers prefer hosts tagged `docker`;
   - a unit with no passing host gets "stays: <first fail>".
4. `--dry-run` prints the plan and stops.
5. Otherwise up to `--parallel` drivers run at once (default: `moves.parallel_per_dest`, 2 concurrent imports per destination). Their output lines are prefixed `[unit]`.
6. The exit code is 0 if every unit moved, else 11 if any unit is frozen, else 12 if any release is pending, else 8. Each unit's own code is in its `data.units[]` entry.

---

## 17. Exit codes and JSON

### 17.1 Exit codes

These extend the global table in [cli.md](cli.md).

| Code | Kind / `error.code` | Outcome | Where the unit runs | Caller should |
|---|---|---|---|---|
| 0 | ok | Moved and released, finished during quiesce, or `--detach` accepted | D (or nowhere, if finished) | — |
| 3 | `no_capacity` | No capacity; nothing touched | S | Retry later, or `--to auto` |
| 5 | `not_ready`: `idle_timeout`, `blocked_wait`, `move_cancelled`, `unit_moving`, `decision_moving` | Not ready; nothing touched | S | Retry |
| 6 | `refused`: `preflight_failed`, `operator_only`, `single_host`, `past_freeze` | Refused; the report is in `error.details.report` | S | Apply the remedy |
| 7 | `unreachable` | Unreachable before freeze; nothing touched | S | Retry |
| 8 | `partial` | Evacuate: some units didn't move | mixed | Read `data.units[]` |
| **10** | `rolled_back` / `move_rolled_back` | Rolled back: S resumed, work intact. `details.cause` is `transient` (transfer, transport, tool crash) or `destination` (verify failed: login, trust, picker, session didn't load, integrity) | S | `transient`: retry. `destination`: fix D per the hint first. |
| **11** | `frozen` / `move_frozen` | Frozen: running nowhere, work intact on S. `details.self_heal_at` is set when S will roll itself back (before the fence). | nowhere | `move resume <id>` (the tick also retries). `rollback --dest-down` only if D is known to be dead. |
| **12** | `release_pending` / `move_release_pending` | Moved; cleanup on S is pending | D | `move resume <id>`. Never roll back. |
| **13** | `in_progress` / `move_in_progress`, `move_lease_held` | Still running: `move wait` timed out, or another driver holds the lease | S or D | `move wait <id>` |

`move wait` exits with the move's terminal code. On timeout it exits 13 `move_in_progress` with `details.state`.

### 17.2 Envelopes

Failure:

```json
{"schema":"airship/v1","ok":false,"command":"move","host":"studio",
 "error":{"kind":"frozen","code":"move_frozen","message":"fix-login is running nowhere: box-b could not be confirmed stopped",
  "hint":"airship move resume mv-20301014T101500-fix-login-a3f9 (the tick retries every 10 min)",
  "details":{"move_id":"mv-20301014T101500-fix-login-a3f9","outcome":"frozen","failed_phase":"verify",
             "source":"box-a","dest":"box-b","source_state":"committing","dest_state":"unreachable",
             "work":"intact on box-a (frozen)","self_heal_at":null,"next":"resume"}},
 "data":null,"warnings":[]}
```

Success `data`: `{move_id, unit, from, to, outcome: "moved"|"finished", target, session_id, seconds, phases[{name, ms}], report, notes[], left_behind[]}`.

Streaming: in `--json` mode without `--detach`, each committed move event is emitted as a JSONL event envelope, and the final envelope comes last (see [cli.md](cli.md)).

### 17.3 Status additions

All fields are optional. `docs/protocol.md` and the app's model must tolerate them being missing.

- **Unit:**
  - `move{id, role: source|dest, phase, peer, state: active|rolled_back|frozen|release_pending|done, outcome, failed_phase, error, hint, warnings[], since}`;
  - `moved_from`, `moved_at`, `move_notes[]`.
- **Host:** `moves[]`, the in-flight records and those needing attention.
- **Visibility:** `rolled_back` stays visible for 10 min. `frozen` and `release_pending` stay until resolved.
- **Decisions:** `status: "moving"`, `moving_from_status`, `moving_to`.

---

## 18. Preflight report

`move check` is read-only. Login and tool facts are cached for 10 min, and `--fresh` re-probes them. `--to all` checks every other host in parallel and shares one source check. The app runs it on drag.

### 18.1 Check shape

```json
{"id":"dest.permissions","area":"dest","level":"warn","title":"box-b asks before tools",
 "detail":"This agent ran with Full Access on box-a. On box-b it will stop at permission prompts (shown in Needs you).",
 "remedy":"Switch box-b to Full Access, or move to a Full Access host.",
 "command":["airship","host","set","box-b","--permissions","unattended","--confirm","unattended box-b"],
 "operator_only":true,"leavable":false}
```

- **Levels:** `pass`, `info`, `warn` (moves anyway; shown), `wait` (the move waits for it), `fail` (refused; nothing touched).
- `--leave <id>` turns a leavable fail into a warn. The left item is recorded in the manifest and named in the resume prompt.
- `--strict` turns every warn into a fail. Agents use it; the app never does.
- **Verdict** is the worst level present, in the order `fail` > `wait` > `warn` > `ok`.

### 18.2 Envelope data

```json
{"verdict":"warn","unit":"box-a:fix-login","from":"box-a","to":"box-b","when":"idle",
 "plan":{"session":{"runtime":"codex","strategy":"resume","id":"01a1…","bytes":2211840},
         "workspace":{"mode":"git-owned","branch":"fix-login","head":"1a2b3c4d5e6f",
                      "lands_at":"/data/home/you/.airship/worktrees/app/fix-login",
                      "path_map":{"/home/you/":"/data/home/you/"},
                      "repo":"mirror clone from github.com/you/app","history":"thin","history_mb":0.3,
                      "carry":{"commits":3,"staged":2,"unstaged":5,"untracked":12,"ignored":0,"mb":1.8,
                               "ignored_examples":[]},
                      "not_carried":[{"path":"web/node_modules","why":"rebuilt"}],"left_behind":[]},
         "stops":["pnpm dev (port 3000)"],"waits_for":["idle (up to 4h)"],
         "model":{"value":"<model>","source":"tier:best","changed":false},
         "permissions":{"source":"unattended","dest":"ask"},"decisions":0,"estimated_seconds":35},
 "checks":[…]}
```

`--to all` returns `{"source": {"checks": […]}, "hosts": {"<id>": {"verdict", "headline", "lands_at", "checks": […]}}}`.

Source session, workspace, process, blocker and container facts are inspected once per check.
Destination probes run concurrently, bounded to eight hosts, using the enrolled service bridge's
optional `move-preflight-v1` capability. The read-only probe compares user-scope MCP names,
version pins, bind-tests source listening ports, probes filesystem case
behavior, and evaluates the destination framework's commands and preflight hook. An unavailable
probe remains a warning rather than a successful fact; `--strict` promotes warnings as usual.
Only a probed case-insensitive destination makes carried case collisions fatal.
The planned landing path is returned before reservation. A check uses a provisional move identity;
a move uses its request-bound identity, so its preflight path matches its reserved workspace.


### 18.3 Check catalogue

The ids are stable. The catalogue is the registry `checks.CHECKS`, and `docs/moves.md` is generated from it.

| Area | Check ids |
|---|---|
| **unit** | `exists`, `alive` ("finished; nothing to move"), `not_moving` (names the id and state), `on_move` (refuse), `runtime_movable`, `adopted` (info when safe; fail when the runtime tree or exact resume is unavailable), `self` (info: "forces --detach") |
| **session** | `id` (fail if it can't be determined exactly), `strategy` (info for resume, warn for handoff, info for fresh), `exclusive` (fail: not quiescent at preflight), `dest_cli` (fail if missing, below the minimum, or logged out; warn if older than S), `model`, `ctx_limit`, `trust` (info), `mcp` (warn: user-scope MCP server names on S that are missing on D) |
| **shared** | `idle` (wait or info), `hard_wait` (wait), `blockers`, `stack` (fail or wait), `strays`, `containers`, `children` (warn: "will be stopped") |
| **git / ws** | `git.op_in_progress`, `git.conflicts`, `git.index_lock`, `git.submodule_dirty`, `git.lfs`, `git.stash`, `ws.mode`, `ws.source_kept`, `ws.carry_size`, `ws.ignored`, `ws.left_behind`, `ws.nested_repo`, `ws.multiple_repos`, `ws.case_collision`, `ws.history`, `ws.repo_config` |
| **dest** | `reachable` (fail → exit 7), `version` (fail on a move API major mismatch, remedy `airship host deploy <id>`; warn on minor skew), `same_host`, `accepts`, `capacity` (fail → exit 3, with counts that include reservations), `memory`, `disk`, `name` (remedy `--rename NEW`), `path`, `branch` (warn), `repo`, `permissions`, `tools` (fail for framework `requires.commands`), `toolchain`, `ports`, `case_insensitive` (info) |
| **framework** | `framework.<id>`: anything the framework `move.preflight` hook returns, in the same shape. Framework fails are leavable as `--leave framework.<id>`. If the hook crashes, the result is `framework.preflight` fail, with the stderr tail and leavable. |

### 18.4 Human render

Rendered on stderr, with JSON on stdout when `--json` is set:

```
Move fix-login  box-a → box-b   (at next idle)
  FAIL dest.capacity     box-b has no heavy slot (1/1)   fix: airship lane ls --host box-b, or --to auto
  WARN dest.permissions  box-b asks before tools — prompts will show in Needs you
                         fix (operator): airship host set box-b --permissions unattended --confirm "unattended box-b"
  INFO ws.ignored        ignored secrets left behind: .env, .env.local
  PASS 17 checks (-v to list)
  Carry  3 commits · 2 staged · 5 unstaged · 12 untracked · 1.8 MB · history thin 0.3 MB
  Lands  ~/.airship/worktrees/app/fix-login · rebuilds: pnpm install --frozen-lockfile (web/)
Not moved: 1 check failed (exit 6)
```

---

## 19. Building blocks

Every block is replaceable. Precedence is repo > framework > built-in. Framework `none` with no repo file runs entirely on built-ins, and CI runs it that way.

| Block | Repo `.airship/move.json` (read at base, §8.4) | Framework `move` block ([frameworks.md](frameworks.md)) | Built-in |
|---|---|---|---|
| carry / skip | `carry[]`, `skip[]` (globs; lists concatenate across layers) | same | Generated directories skipped; ignored files never carried |
| caps | `max_carry_mb` | same | 500 |
| blockers | `blockers[]` | `blockers` (declarative) + `preflight` hook (JSON facts in, checks out) | §12.1 generic classes |
| busy probe | — | `refresh.busy_probe` (shared with refresh) | dialog, refresh phase, git, IRREVERSIBLE |
| destination requirements | — | `requires.commands` (with `for_roles`), `roles.<r>.permissions.requires_unattended`, `roles.<r>.on_move` | runtime installed and logged in |
| prompt extras | — | `resume_note` template | §13 |

### 19.1 Blocker entries

There is one canonical format for repo and framework blockers:

```json
{"label":"e2e stack lock","pidfile":"/tmp/app-e2e.lock/pid","status":"wait","remedy":"wait for the e2e run"}
{"label":"gate running","argv":"(^|/)make\\s+check\\b","status":"wait"}
{"label":"db migration","command":"test ! -e .migrating","status":"fail","remedy":"finish the migration"}
```

| Kind | Matches when |
|---|---|
| `pidfile` | The pid in the file belongs to the unit's tree. |
| `argv` | The regex matches an argv in the unit's tree. |
| `command` | Run in the workspace with a 10 s timeout, it exits non-zero. Its first stdout line is the reason. Needs a trusted repo. |

`status` is `wait` or `fail`. The framework short form `{process_argv: [re], lock_files: [path], compose_project: re}` expands to these entries, with `status: "wait"`.

### 19.2 Core registries

Each registry is a plain data table that tests and forks may replace: `checks.CHECKS`, `freeze.IRREVERSIBLE`, `carry.SKIP`, and per-adapter `blocking_screens`.

---

## 20. App UX

The app is a thin client over the CLI. [app.md](app.md) owns layout and styling; this section defines the move flows.

### 20.1 Drag

- A row is draggable when the unit is alive, not leased and `on_move != refuse`. `other` rows with a runtime are draggable too (adopt + move). The payload is `airship-move\t<host>\t<unit>`.
- On drag start the app runs `airship move check <host:unit> --to all --json`.
- Each host section shows a chip:
  - "checking…";
  - "drop to move" (accent);
  - "drop to move · 2 warnings" (amber);
  - "waits: merge in progress" (amber);
  - the first failing check's title, with the section dimmed to 40%. Dropping there flashes the reason.
- Host ids and labels come from `airship host ls --json`.

### 20.2 Drop sheet

- **Header:** "Move fix-login to box-b". Subline: "box-a → box-b · lands at ~/.airship/worktrees/app/fix-login".
- **When:** "At next idle — nothing is lost", or "Now — the current turn is interrupted and re-run".
- **Permissions** (always visible):
  - A line names D's mode in the same words as the host badge: "box-b: Asks first", "box-b: Auto-review", or "box-b: Full Access — runs tools without asking" (amber).
  - When it differs from the source, an amber line adds the `dest.permissions` detail, e.g. "This agent ran with Full Access on box-a. On box-b it will pause at permission prompts and show in Needs you."
  - A "Change box-b permissions…" button opens the host Permissions sheet ([app.md](app.md) §7). That sheet explains each mode and how to undo it, and needs the host id typed before switching to Full Access. When it closes, the drop sheet re-runs the check.
- **Will carry:** the changed-file counts. Ignored secret names appear separately as left behind.
- **Won't carry:** rebuilt dirs, and files left behind with the reason for each. Each leavable fail gets a checkbox ("Leave the dirty submodule vendor/x behind") that adds `--leave`.
- **Plan:** session resume, handoff or fresh; where the repo comes from and the history size; services that will stop; the model that will be used.
- **Checks:** fails first (red), each with its remedy and a "Copy fix" button; then waits and warnings (amber); then "17 checks passed", collapsed.
- **Button:** "Move", or "Move after it finishes" when there are waits (adds `--after-blockers`). It is disabled while checking and while any unticked fail remains.
- The app runs `airship move … --detach --json` and follows progress through its normal status feed.

### 20.3 Progress

- The source row becomes a ghost with a phase badge: "→ box-b · waiting for idle | stopping | packing | copying | rebuilding | starting | verifying | handing over". Hovering shows a phase stepper with timings from `move show`.
- The destination section shows an arriving row: "from box-a · verifying".
- Arrived rows show "from box-a" plus any of these chips: handoff, permissions changed, model changed, worktree kept.

### 20.4 Terminal states

These persist. A "Moves" strip appears only while at least one exists.

| State | What the user sees | Actions |
|---|---|---|
| rolled_back | Amber: "Move failed at verify: codex not logged in on box-b — still on box-a, work intact" | [Try again] [Try another host] [Details] |
| frozen | Red, with an urgent notification: "Not running anywhere. Work is safe on box-a. box-b can't be reached to confirm it stopped." Before the fence it adds: "box-a brings itself back at 14:32". | [Retry now] [Bring back on box-a…] |
| release_pending | Amber: "Running on box-b. Cleanup on box-a didn't finish." | [Finish] |
| Decisions of a moving orchestrator | Greyed out: "moving with planner". An answer typed now is queued and sent after the move. | — |

"Bring back on box-a…" opens a confirmation sheet:
- Body: "Only do this if box-b is off or gone. If box-b comes back with a running copy, you'll be asked which to keep."
- Button: "box-b is down — bring back on box-a". It runs `move rollback <id> --dest-down=box-b --operator`.

### 20.5 Evacuate

- The host header menu has "Evacuate box-a…". It opens a sheet with the `--dry-run` plan (unit → host, or "stays: reason"), a toggle for orchestrators, and When, then the button "Evacuate N units".
- **Evacuate offer** (offer only, never automatic; [app.md](app.md) §9.5). It applies to the app's own host when that host is in the inventory and has movable units:
  - triggers: display sleep on battery, will-sleep, battery ≤ 15%, or 3 network drops within 10 min;
  - it shows a banner and a notification, never acts by itself, and snoozes for 30 min when dismissed;
  - its copy says a move needs the machine awake for a few minutes.

**Notifications:** frozen (urgent); rolled_back and release_pending (normal); moved (quiet).

**Dev aids:** `AIRSHIP_DRAG=<host>:<unit>`, `AIRSHIP_MOVESHEET=1`, `AIRSHIP_EVACUATE_OFFER=<reason>` ([app.md](app.md) §18). Synthetic fixtures cover every state, using neutral paths.

---

## 21. Config

All keys are optional and live under `moves` in `config.json` ([config.md](config.md)). Each can be overridden with env `AIRSHIP_MOVE_<KEY>`.

| Key | Default |
|---|---|
| `idle_wait_s` | 14400 |
| `verify_s` | 90 |
| `transport_window_s` | 600 |
| `install_timeout_s` | 900; compatibility-only, ignored by moves |
| `max_carry_mb` | 500 |
| `warn_carry_mb` | 100 |
| `max_file_mb` | 10 |
| `carry_ignored` | false; ignored files are never carried |
| `max_history_mb` | 2000 |
| `disk_floor_gb` | 5 |
| `retain_days` | 7 |
| `reservation_ttl_s` | 7200 |
| `self_heal_min` | 30 |
| `auto_resume` | true |
| `parallel_per_dest` | 2 |

Per-host keys under `hosts.<id>`: `accepts`, `evacuate_target`, `repos`, and a `moves` overlay. The permission mode is set only with `airship host set --permissions`; repo executables are gated by `airship repo trust`.

---

## 22. Module and recovery ownership

Engine moves owns transition legality/checks/facts/workspace/carry/freeze/host jobs,
controller driver, stream, prompts, evacuation and retention. It reuses unit launch/delivery,
placement, decision parking, repo and host adapters. Storage owns move SQL; transport owns
verified channels. Unit core does not import moves; it checks shared lease fields. See service.md
§§1, 7 for module edges, epoch fences and process/input claims.

For each phase, record intent and created-artifact provenance before effects and receipt after
verified completion: snapshot/transfer stage by manifest hash; prepare by created paths/refs,
workspace/index/session digest and trust metadata; freeze by separate process-start-bound stop
proof and session quiescence; start by immutable launch ID/pane stamp/process start; go by input
attempt and exact native receipt; release/abort by digest and salvage/backup-ref receipt.
Crash recovery inspects those receipts and native facts; a generic successful RPC is not proof
of a filesystem or process effect. Revalidate content immediately before removal; retain/salvage
changed work and preserve unique commits. An incomplete delete must resume only the recorded
owned artifact, never broaden cleanup.

Fence/self-heal share source revision CAS; abort/start share destination revision CAS. Source
committing and destination verified are never reversed because of timeout. Decision parking,
restoration, runner exec hold and reservation TTL stay as §§12–15 specify. Unknown continuation input is never retyped or used as rollback authority. Once the destination
conversation is verified, its separate continuation outcome permits terminal commit with a visible
reason and a usable destination (§25.1). Test every side-effect/transaction seam,
not only the final phases. Forced destination-down is the existing explicit operator exception;
if a live destination later returns, preserve both and file reconciliation with salvage.

---

## 23. Spikes (before the adapter work)

These must pass before §11 is built. Each one is recorded with the CLI version it ran against.

- Claude and Codex idle resume with no prompt both open at the input box.
- Codex resumes a copied `.jsonl` and a copied `.jsonl.zst` in a clean `CODEX_HOME`, including paginated rollouts.
- Codex folder trust on an airship worktree on D.
- Detecting the holder of a thread-writer lock.
- The shape of `claude agents --json`.

---

## 24. Tests

These are part of the gate before the repo goes public (see [testing.md](testing.md)).

| Layer | Cases |
|---|---|
| **Pure checks** | A table test from facts to level for every catalogue id; `--strict`; `--leave` on leavable vs non-leavable checks; verdict ordering; framework hook crash → leavable fail. |
| **State machines** | Every illegal edge raises, notably `verified→aborted`, `rolled_back→committing`, and `committing→rolling_back` without confirmation or `--dest-down`. The abort-vs-start CAS race. The tick self-heal vs fence CAS race. |
| **Workspace round trip** (real git, 3 clones) | Local commits; staged and unstaged changes to the same file; deletion; binary; exec bit; symlink (and home remap); unicode, space and newline in names; ignored `.env` reported by name without reading its content; ignored build outputs and dependency directories skipped; a large clean tracked tree carries only its tiny delta; per-file and total caps; intent-to-add, skip-worktree, sparse; case collision vs a case-insensitive D; multi-repository folder refused; nested repo; dirty submodule refused and left; LFS; stale `index.lock`; idempotent re-prepare; a corrupted file caught; a different `$HOME` on D; release keeps a worktree changed after freeze; abort salvages a diverged workspace. |
| **Classification** | git-owned, git-sole, git-shared (mtime rule), dir, none; the source checkout is never modified. |
| **Repo resolution** | Config, index, same path, existing mirror, new mirror (reachable), init + full bundle (unreachable or no remote); URL normalization (scp, https, ssh alias); a fork matched by root commit; a remote named `upstream`, default branch `trunk`; a minimal thin bundle, and none when D has HEAD; moving back with nothing pushed. |
| **Branches** | Absent; fast-forward; diverged → `airship/<unit>/<b>`; checked out elsewhere → rename; default or detached → `airship/<unit>`; never reset; release deletes only owned, unchanged branches. |
| **Deps** | A fixture tree per detector; the mirror rule (a lockfile without its dep dir → no job); corepack fallback; yarn berry vs classic; uv workspace; failure → note, never fatal; direnv mirrored trust; repo and framework replace; untrusted repo executable skipped. |
| **Freeze** | Hard waits hold under `now` (dialog, refresh, git, irreversible, busy probe); declared blockers of each kind, wait vs fail; shared stack; strays killed in an owned worktree vs left alone in a checkout; owned containers keep the worktree; ports captured and bind-tested; quiescence failure before freeze (fail) and after (rollback). |
| **Adapters** | Claude slug fixtures (`/tmp` symlink, long path). Codex id selection ignores sub-agent rollouts and refuses when ambiguous. `.jsonl` and `.jsonl.zst` carried to the same relative path, plus the index line and child rollouts. The TUI argv has `tui.resume_cwd` and no prompt. **D's mode wins**: Full Access S → ask D emits no bypass flag; ask S → Full Access D adds it. `requires_unattended` fail. Explicit model missing from the roster → warn and launch unchanged; tier re-resolve warn; default info. Blocking screens per CLI version. |
| **Runner units** | A runner lane moved mid-agent-step: the unit dir travels, it is held at `airship exec` until `go`, completed steps are skipped, the exec key resumes the same session, and the PR step runs once. A unit that finishes during quiesce → exit 0 `finished`. |
| **Prompt** | Paths only when different; services; branch rename; interrupted turn; model change; orchestrator line; `resume_note`. |
| **Crash matrix** (generated) | A simulated set of hosts: a fake transport plus a ledger of live processes per host. For each of the 13 steps × each fault {refuse, fail, short unknown, unknown beyond the window, durable driver-job/service termination before/after a state/event transaction, S reboot, D reboot, concurrent forced rollback, second driver / take-over, controller sleep}: run, then `resume` until terminal. Assert G1 (never more than one live copy, at any instant), G2 (S's digest unchanged unless released), G6, a terminal code in the expected set, that a second `resume` is a no-op with the same code, and that losing derived driver progress doesn't change the outcome. |
| **Concurrency** | The tick, Stop hook, clear watcher and `send` all hammer a unit during quiesce and freeze: no `/clear` after the lease, no restart, `send` → 5. A SessionEnd from the freeze records `frozen`. An answer during the move → 5, then delivered exactly once after `go`. Two moves plus an evacuate onto one host never exceed its slots (reservations). |
| **Evacuate plan** | Caps, heavy first, `accepts`, `evacuate_target`, an unhealthy host skipped, the docker tag, per-destination concurrency, exit rollup. |
| **E2E** (3 fake hosts: separate `AIRSHIP_HOME`s, `tmux -L` sockets, an ssh shim, the installed native executable, stdin closed; one host with a macOS-style home root) | A lane, an agent and an orchestrator (with an open decision) keep their session id and a byte-exact workspace. `--when now`. `AIRSHIP_MOVE_FAULT=<step>:<kind>` (honoured only with `AIRSHIP_TEST=1`) produces every exit code: 0, 3, 5, 6, 7, 8, 10, 11, 12, 13. The fault injector abruptly terminates the fixture driver job or host service at each phase; restart the isolated service and resume its durable job (including the tick reconciliation path) until the move finishes. All original phase, workspace, session and live-copy crash assertions remain required. S self-heals before the fence. D's permission mode applies. `move check --to all` validates against its schema. All of this under framework `default`, `none` and a deleted framework. |
| **App** | Decoding `move{}` with missing fields; the sheet state builder (leave toggles and waits → argv); fixture renders of every progress and terminal state; the permission-change path from the drop sheet. |
| **Manual, recorded in the PR** | One real Claude move and one real Codex move between two machines (one with a `.zst` rollout, one onto an Asks-first host); one injected rollback; one move to a host that has never seen the repo (mirror), and one with no remote access (full bundle). All in a throwaway `AIRSHIP_HOME` and tmux socket. |

---

## 25. Build order

1. `records.py` and the crash-matrix simulator, which prove the protocol in isolation.
2. The `airship/repo/*`, `workspace.py` and `carry.py` round trip.
3. `checks.py`, `facts.py` and the report renderer.
4. `hostops.py`, `driver.py` and `stream.py`, run against the stub runtime.
5. The lease checks in core: send, tick, hooks, clear watcher, sweep, answer, and the exec hold.
6. The spikes (§23), then the Claude and Codex adapter move methods with fixtures.
8. Evacuate.
9. The app sheet, states, the permission-change path, and the evacuate offer.
10. `docs/moves.md`, with the exit-code table and the check catalogue generated from the registries.

### 25.1 Same-service native cutover

An explicit same-host destination may exercise both roles on one service, including a
single-host inventory. This cutover path retains the unit name, copies its workspace into
the move-owned destination directory, and keeps the source workspace. The source and
destination records share the authoritative database generation. Destination reservation
admission excludes the source unit's existing slot from the replacement capacity check.
The unit's native session ID remains unchanged; the resumed process receives a new immutable
launch ID. The destination launch is admitted only against the persisted source fence and
its matching destination start intent.

The durable job advances from source and destination records, independently of the invoking
client. Public wait observes the job. Ordinary admission, input, control, refresh, session clear
and reconciliation respect its unit lease. Hooks may record current-launch turn observations
without acquiring move authority. Decision parking and restoration use the same writer.

Before continuation input, the job persists the exact launch, session, transcript device,
inode, byte offset and text. It reserves a shared delivery attempt tied to that exact Move
step, driver, record revision and unit lease. Every input check revalidates those fences along
with the ordinary pane, process, policy, conversation and receipt ownership. Paste and Enter
use the shared durable effect boundaries, adapter composer extraction and bounded render wait.
The first eligible native user event is matched by the shared versioned receipt rule, including
native wrappers and whitespace normalization; display text and idle state are never receipts.

Recovery reads the original attempt and never types continuation input again. A reservation
interrupted before paste is closed as no effect. A confirmed receipt is retained. Otherwise the
bounded continuation check records an explicit unknown outcome and diagnostic without inventing
a receipt. After verifying the same destination launch and authentic conversation, this outcome
allows source release and destination commit: the continuation is distinct from the relocated
conversation. The destination lease is released and ordinary input is usable. Move results,
inspection and unit move notes retain the continuation reason. Legacy unknown continuation
steps without shared attempts follow this same non-replaying terminal recovery.

Local and forwarded Move and Move resume responses allow 180 seconds, exceeding their
120-second service wait. Move wait allows its requested duration plus a 60-second margin,
with the same default service bound. Internal commit forwarding covers the shared input wait.

Delegated move bodies bind the move and unit, source and destination hosts and database
generations, destination role, driver and phase epochs, and frozen manifest digest. Bounded
chunks additionally bind their offset, total, bytes and digest. The authenticated channel
covers the body. These fields narrow a verified job; they do not establish caller or job
identity. Cross-host mutation additionally requires durable controller job authority and
peer receipts accepted under that authority. A local record lookup or caller-supplied JSON
cannot substitute for those receipts.

### 25.2 Durable controller authority

An authenticated peer request may carry a move-job principal constructed only from the
source service writer's persisted controller record. Its scope binds the move and unit,
both hosts and database generations, destination role, driver epoch, controller revision
as phase epoch, and manifest digest. Forwarding revalidates that scope against the durable
record before and after connection. This authority permits only private move host operations.
It carries no operator, unit, helper or general command authority and cannot forward onward.

The destination accepts controller receipts only over the enrolled source service channel
and records them separately from local role records. The source similarly records destination
receipts returned on that channel. Receipts must match the immutable binding, driver and
manifest, and their revisions cannot regress or change contents at an equal revision. Local
fence, release and rollback transactions consult those receipts when the peer role is remote.
Transfer chunks are bounded, digest checked, ordered and idempotent; a differing replay
never overwrites an accepted prefix. Preparation verifies the complete bundle digest.

### 25.3 Native restart and recovery work

Runner moves hold the current exec key before stopping its owned tree. The destination
imports the latest completed and unfinished keys and parked decisions through the service
writer. It starts the runner with its resume environment, waits for a persisted exec-hold
arrival, verifies the held key and carried native files, then releases the hold at go.
Command units defer their process launch until go. The move continuation is bound to the
carried unfinished key, rather than every future exec invocation.

An explicit handoff records its exact native transcript baseline before requesting the
handoff through the move-authorized input gate. Unknown input delivery is inspected and
never typed again. Freeze waits for a changed handoff file and idle, with a five-minute
handoff budget. A handoff or a session without history allocates a fresh destination session
at preflight; an established exact-resume move keeps its native ID. Handoff content and the
old transcript are carried in the digest-checked bundle and referenced by go.

Retained bundle garbage collection requires a terminal record, matching retention receipt,
matching full bundle digest and expiry. It removes only that retained bundle. Workspaces and
native transcripts are retained when ownership or change safety cannot be established.
Before the fence, source self-healing and a late fence contend on the same writer revision;
a winning self-heal invalidates unresolved source attempts and restores the source launch.
After the fence, rollback requires a destination abort receipt following confirmed process death.

Controller requests for host-qualified sources inspect the source through a separate authenticated
request and probe destinations from the controller. The source revalidates the planned revision
before leasing; source jobs use their own move authority and never forward the controller caller.
All-destination reports exclude the source host even when the controller is another host.
A same-model native context observation overrides roster windows when deriving landing limits;
unobserved carried percentages retain a known token limit or warn that the limit is unresolved.
Carried Codex rollout metadata stays byte-identical. An exact resumed rollout whose original cwd
differs is accepted only with a verified owned opener and its current native cwd at the landing
workspace. Destination folder trust authority is prepared during reservation before source
freeze, under §11.6's exact import-created directory rule. Its native dialog exception uses the
shared durable control path during verification. Unresolved trust, login and picker dialogs
still report their kind and roll back before commit.

## Work recovery while a source is unavailable

Periodic recovery checkpoints are independent of move session transfer and stop proofs.
A controller or enrolled peer can retain work-only copies over the authenticated bridge and
restore them into a fresh workspace while the captured source is offline. Checkpoints preserve
HEAD ancestry, the index, working modifications and nonignored untracked files under the
opt-in and bounded contract in service.md. They carry source/unit/launch/session metadata and
snapshot age, but no mutable native session log, runtime launch or quiescence claim. Restoring
work never grants permission to resume an exact runtime session or bypass move fencing.
