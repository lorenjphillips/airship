# Runtimes: adapter interface and the claude, codex and stub adapters

A **runtime** is the agent CLI that runs inside a unit's pane. v1 ships exactly two: `claude` (Claude Code)
and `codex` (Codex CLI). A third adapter, `stub`, exists only for tests and `airship tour`;
`airship runtimes ls` lists it only when `AIRSHIP_TEST=1` is set. There are no generic shell or
provider adapters.

Units that run a plain command (`lane run -- argv`, framework runners) have `runtime: null`. Core
handles them directly; they are not a runtime and are out of scope here (see `00-architecture.md`).

Related docs: `00-architecture.md` (units, caps, PaneView), `config.md` (model, effort and ctx-limit
resolution, permission config), `tmux-and-decisions.md` (servers, tags, inbox, other rows, the tick),
`moves.md` (the move protocol that calls §12), `frameworks.md` (brief, refresh texts, busy probe,
`airship exec`), `cli.md`, `testing.md`.

---

## 0. Rules

1. **Core never branches on a runtime name.** Every runtime-specific behaviour sits behind the
   `Runtime` protocol (§2). A lint fails on `"claude"` or `"codex"` literals outside engine runtime adapters and synthetic tests.
2. **Never edit the user's global agent config.** Airship never writes to `~/.claude/settings.json`,
   `~/.codex/config.toml`, Codex `notify`, or a user-scope hook. Everything is set per session through
   flags, `--settings <file>` and `-c key=value`. The one exception is the Claude folder-trust entry
   (§3.2). It is recorded so `uninstall` can remove it.
3. **Always pass the permission flag explicitly** (§3.1). Then the user's own `defaultMode` or
   `approval_policy` can't quietly loosen a unit beyond the host's mode.
4. **Pass no `--model`/`-m` and no `--effort` when the resolved value is `null`.** The CLI then
   uses its own default. No model id appears anywhere in the adapters.
5. **Degrade, don't crash.** An unreadable transcript, a `.jsonl.zst` rollout, unfamiliar screen text or
   a missing session record turns into `None` or `unknown` with a reason. It never becomes an exception
   that escapes the adapter.
6. **Capture each pane's screen once per poll.** Adapters take a `PaneView` (`00-architecture.md`), whose
   `screen()` result is memoized. An adapter never calls `capture-pane` on its own; the only exceptions
   are `send()` and the submit check (§10).
7. **Library code only.** Adapters return values or raise `AirshipError`, and never print. The `hook`
   command is the only place that writes native runtime JSON to stdout.

## 1. Adapter ownership

Native runtime adapters live in `airship-engine::runtimes`, divided by supported runtime,
with shared capability/observation/receipt records. Screen/session fixtures remain language-neutral
synthetic data. Mutable capabilities/roster/observation caches are SQLite projections; native
transcripts remain files. No other engine domain branches on runtime names. Service.md §§1–2
owns crate/module and request boundaries.

## 2. Adapter contract shapes

The following frozen legacy-reference notation enumerates adapter fields and behavior, not
Rust signatures, file ownership or an implementation prescription. Preserve observable contracts;
implement only consumer-used typed records/methods in engine runtime adapters. Production I/O,
state/event transactions, process identity and operation ownership follow service.md. Legacy
function signatures and Python-specific helpers do not constrain Rust API design.

```text
@dataclass(slots=True, frozen=True)
class RuntimeCaps:
    hooks: bool               # native hooks drive state         claude T  codex F  stub T
    session_id_at_launch: bool  # id chosen by airship           claude T  codex F  stub T
    refresh_mode: str         # "handoff" | "compact"            claude handoff  codex compact  stub handoff
    exec_mode: bool           # headless one-shot supported      all T
    idle_resume: bool         # resume with no prompt, idle at the input box   all T
    roster_source: str        # "native" | "merged"              codex native  claude merged
    interrupt: bool = False   # supports interruption of a turn without ending the session

@dataclass(slots=True)
class ToolCheck:
    installed: bool; path: str | None; version: str | None; min_version: str
    logged_in: bool | None; remedy: str | None           # e.g. "airship runtimes sign-in claude"

@dataclass(slots=True)
class ModelInfo:
    id: str; label: str; window: int | None; max_window: int | None; compact_pct: float | None
    efforts: list[str]; default_effort: str | None; hidden: bool; priority: int | None
    sources: list[str]; window_source: str          # "roster" | "config" | "id" | "assumed"

@dataclass(slots=True)
class LaunchSpec:                       # built by core/units.py from UnitSpec + resolution
    unit: str; role: str; cwd: str; unit_dir: str
    mode: str                           # "tui" | "exec"
    model: str | None; effort: str | None
    ctx_limit: int | None               # resolved by config.md's chain; None = runtime-native
    permission: str                     # "ask" | "auto" | "unattended"  (effective, §3.1)
    allow: list[str]                    # exec + ask only: Bash prefixes the role pre-allows
    brief: str | None                   # rendered brief text (core mechanics + framework sections)
    prompt: str | None                  # first user message; None = start idle
    session_id: str | None              # claude/stub: chosen uuid4; codex: None
    resume_id: str | None               # resume this session instead of starting fresh
    hooks: bool                         # unit caps need hooks (refresh or inbox), or always for claude
    skills_dir: str | None              # framework skills packaged as a plugin dir (claude)
    extra_dirs: list[str]               # e.g. git common dir of a worktree
    env: dict[str, str]                 # AIRSHIP_UNIT, AIRSHIP_HOME, AIRSHIP_HOST, AIRSHIP_BIN, …

@dataclass(slots=True)
class LaunchPlan:
    argv: list[str]                     # the CLI invocation; core wraps it (§3.1)
    env: dict[str, str]
    files: dict[str, str]               # path → content, written (0600) before launch
    stdin: str | None                   # path to feed on stdin (exec), or "/dev/null"
    session_id: str | None              # known now (claude/stub) or None (codex: discovered)
    notes: list[str]                    # e.g. "effort clamped to high", "auto unsupported: ask"

@dataclass(slots=True)
class Observation:                      # one pane, one poll
    activity: str                       # starting|working|needs_you|asked|idle|stopped|unknown
    reason: str; since: int | None
    blocked: "Blocked | None"
    draft: str                          # undimmed text in the input box
    turn_active: bool | None
    session_id: str | None; transcript: str | None
    ctx_tokens: int | None; last_message: str; model_seen: str | None

@dataclass(slots=True)
class Blocked:
    kind: str                           # permission|question|trust|login|bypass_confirm|picker
    text: str; options: list[str]; fingerprint: str; since: int; source: str   # hook|session|screen

@dataclass(slots=True)
class SessionRef:
    id: str | None; files: list[str]; bytes: int; open_by: list[int]; runtime_version: str | None
    warnings: list[str]                  # preflight-visible carry omissions

@dataclass(slots=True)
class ExecEvent:                        # one parsed line of a headless run's JSONL output
    session_id: str | None; kind: str   # session|message|tool|denied|tokens|done|error
    text: str; tokens: int | None
```

```python
class Runtime(Protocol):
    name: str
    caps: RuntimeCaps
    min_version: str

    # discovery and tools
    def check(self, *, fresh: bool = False) -> ToolCheck            # cached 10 min (state/tools.json)
    def sign_in_status(self) -> bool | None                       # native CLI status, no credentials read
    def sign_in_plan(self) -> dict                                # argv, env, manual_code; Unsupported CLI refuses
    def sign_in_update(self, output: str) -> dict                  # classified URL, device_code, input_required only
    def sign_in_input(self, code: str) -> str                      # validated native browser return code
    def detect(self, args: str) -> bool                             # a process cmdline is this CLI
    def probe(self) -> dict[str, bool]                              # capability flags, §14
    def roster(self, *, refresh: bool = False) -> list[ModelInfo]   # §11
    def context_window(self, model: str | None) -> int | None
    def observed_window(self, state: dict) -> int | None  # exact session, full window; None without evidence
    def efforts(self, model: str | None) -> list[str]

    def usage(self, sessions: list[dict]) -> dict  # accounts[], sessions{session_id: {tokens, observed_at}}

    # launch (§3)
    def permission_argv(self, mode: str, unit_mode: str) -> list[str]   # raises Unsupported
    def launch(self, spec: LaunchSpec) -> LaunchPlan                # fresh session (tui or exec)
    def resume(self, spec: LaunchSpec) -> LaunchPlan                # spec.resume_id set
    def parse_exec_line(self, line: str) -> ExecEvent | None

    # sessions (§4)
    def session_id(self, pv: PaneView, state: dict) -> str | None
    def transcript(self, session_id: str, cwd: str) -> str | None

    def transcript_source(self, state: dict, cache: dict)  # (known session id, optional path); cache across follow wakes
    def transcript_parser(self, session_id: str)  # incremental Parser: feed(record, byte_offset) -> events

    # hooks (§5)
    def statusline(self, payload: bytes, *, unit: str | None, launch_id: str | None, command: str | None) -> util.Proc
    def hook_settings(self, spec: LaunchSpec, hook_cmd: list[str]) -> dict | None
    def normalize_hook(self, event: str, payload: dict) -> tuple[str, dict]
    def hook_response(self, event: str, result: dict | None) -> dict | None

    # activity, gate, context (§6–§8)
    def observe(self, pv: PaneView, state: dict, cache: dict) -> Observation
    def blocked(self, pv: PaneView, state: dict) -> Blocked | None
    def dialog_key(self, pv: PaneView, choice: int) -> str | None # one Up/Down/Enter, or unsupported
    def idle_reason(self, obs: Observation, pv: PaneView) -> str    # "" = idle
    def ready_for_input(self, pv: PaneView, state: dict, obs: Observation) -> str   # "" = ready
    def ctx_tokens(self, transcript: str | None) -> int | None

    # refresh and delivery (§9, §10)
    def refresh_text(self, request: str) -> str                     # handoff ask, or "/compact"
    def clear_text(self) -> str                                     # "/clear"
    def send(self, server: Server, pane: str, text: str) -> None
    def submitted(self, server: Server, pane: str, state: dict, t0: float) -> bool
    def interrupt(self, server: Server, pane: str) -> None          # Esc, then wait 4 s

    # moves (§12) and adopt (§13)
    def session_ref(self, unit: Unit, pv: PaneView | None) -> SessionRef
    def session_quiescent(self, ref: SessionRef) -> str             # "" or why not
    def export_session(self, ref: SessionRef, out_dir: str) -> dict          # {runtime, id, files, index_line?}
    def import_session(self, blob: dict, bundle_dir: str, dest_cwd: str) -> list[dict]   # created[]
    def carry_strategy(self, ref: SessionRef, dest_facts: dict) -> tuple[str, str]       # resume|handoff|fresh, reason
    def verify_resumed(self, pv: PaneView, session_id: str, t0: float, size0: int) -> str  # "" ok
    def verify_session_files(self, blob: dict, dest_cwd: str) -> str  # "" ok; held runner sessions (moves.md §4.3)
    def last_step(self, transcript: str | None) -> str
    def parse_observed(self, argv: list[str]) -> dict               # {model, effort, permission}
    blocking_screens: dict[str, list[re.Pattern]]                   # login|trust|picker|permission
```

`Unsupported(reason)` is the only exception the protocol defines. Every other failure raises
`AirshipError` (`cli.md` §3 has the exit-code table): `not_ready` (5) for a gate that is closed, `refused`
(6) for policy, `usage` (2) for invalid effort or ctx values, `not_found` (4) for a missing session.

## 3. Launch

### 3.1 Common to every runtime

**How a unit is wrapped.** Core writes `<unit_dir>/launch.sh` (mode 0700) and starts the tmux session
with the short command `<login shell> -l -c 'exec /bin/sh <unit_dir>/launch.sh'`. The script:

```sh
#!/bin/sh
# generated by airship; regenerated on every start, restart and resume
export AIRSHIP_UNIT='planner' AIRSHIP_HOME="$HOME/.airship" AIRSHIP_HOST='studio' AIRSHIP_BIN="$HOME/.airship/bin/airship"
cd '/path/to/cwd' || exit 97
'claude' '--session-id' '…' …            # LaunchPlan.argv, shlex-quoted; stdin redirect when set
rc=$?
echo; echo "[airship: planner exited ($rc) — airship restart planner]"
exec "${SHELL:-/bin/sh}" -l
```

- Because the argv lives in a file, argument length is never limited by the tmux command. The Codex brief
  is passed inline as a TOML string, so no `_toml-string` helper is needed.
- `oneshot` units (lanes) omit the final `exec $SHELL` line. Their pane dies and `remain-on-exit`
  keeps it visible until sweep.
- The exit line is what `00-architecture.md` activity rules match on.

**Unit dir files** (`$AIRSHIP_HOME/units/<unit>/`, mode 0700; moves carry the whole dir):

| File | Written by | Runtime |
|---|---|---|
| `launch.sh` | core | all |
| `brief.md` | core (rendered brief) | claude: `--append-system-prompt-file`; codex: inlined as `developer_instructions` |
| `settings.json` | claude adapter (§5) | claude, stub |
| `prompt.md` | core | exec mode stdin |
| `handoff.md` | the agent | refresh (§9) |
| `last-message.txt` | codex exec `-o` | codex exec |
| `exec.jsonl` | core (tee of exec stdout) | exec mode |

**Permission flags** (the host's effective mode; `config.md` and `tmux-and-decisions.md` own
how it is chosen, confirmed and displayed):

| Mode | claude TUI | claude exec | codex TUI | codex exec / exec resume |
|---|---|---|---|---|
| `ask` (default) | `--permission-mode acceptEdits` | `--permission-mode dontAsk --allowedTools <Read Glob Grep Edit Write Bash(p:*)…>` | `-s workspace-write -a on-request` | `-c sandbox_mode="workspace-write" -c approval_policy="never"` |
| `auto` | `--permission-mode auto` | `--permission-mode auto --permission-prompts none` | `--approve-for-me` | `--approve-for-me` (exec only; `exec resume` falls back to the `ask` row) |
| `unattended` | `--dangerously-skip-permissions` + `skipDangerousModePermissionPrompt: true` in the per-session settings | `--dangerously-skip-permissions` | `--dangerously-bypass-approvals-and-sandbox` | `--dangerously-bypass-approvals-and-sandbox` |

- Core resolves role `allow` only for `ask` and `auto` launches; `unattended` launches ignore it except
  `write_dirs`, which still become extra writable directories.
  Read-only narrowing resolves the launch mode to `ask` and sets `AIRSHIP_ACCESS=read`.
  Adapters translate this resolved decision: Claude adds `--disallowedTools Edit Write NotebookEdit`
  and omits write tools from exec allowlists; Codex uses `sandbox_mode="read-only"` with
  `approval_policy="on-request"` for TUI or `"never"` for exec. They do not choose a different mode.
  Status and `show` expose the applied mode and `permissions.read_only`.
- The `-c` form is used for Codex exec because `codex exec resume` has no `-s`.
- `permission_argv()` checks `probe()` (§14). A mode the installed CLI lacks raises `Unsupported`.
  Core then uses `ask` and records `permissions.degraded` with the reason. **No mode ever falls back
  to a looser one.**
- Exec mode can never show a prompt. In `ask`, a command outside the sandbox or allowlist fails the
  tool call and is recorded as a denial (§3.2, §3.3).
- `parse_observed(argv)` reads these same flags back. Status uses it for adopted units and other rows
  (`source: "observed"`).

**Model and effort.**
- Effort is validated against `efforts(model)` (claude: from `--effort (…)` in `--help`; codex: the
  model's `supported_reasoning_levels`). An invalid explicit value exits 2 `invalid_effort` and lists the
  valid ones. A tier-derived value that isn't supported is clamped to the nearest supported level, with a
  note `effort_clamped`.
- A model missing from the roster is passed through unchanged, and the unit gets
  `model_warning` (§11).

### 3.2 Claude

TUI, fresh:
```
claude --session-id <uuid4> --settings <unit_dir>/settings.json
       [--append-system-prompt-file <unit_dir>/brief.md] [--add-dir <unit_dir>] [--add-dir <dir>…]
       [--plugin-dir <skills plugin dir>] [--model <model>] [--effort <e>] -n <unit>
       <permission argv> [<prompt>]
```
TUI, resume: the same with `--resume <sid>` in place of `--session-id <uuid4>`.
- No prompt means the session resumes idle at the input box (`caps.idle_resume`).
- `--continue` is never used. Resume is always by exact id.

Exec (`airship exec`, headless):
```
claude -p --output-format stream-json --verbose --session-id <uuid4>
       [--append-system-prompt-file <brief>] [--add-dir …] [--model …] [--effort …] <permission argv>
       < <unit_dir>/prompt.md
exec resume: claude -p --output-format stream-json --verbose --resume <sid> <permission argv> "<continuation>" < /dev/null
```
`parse_exec_line` reads:
- `session_id` from the `system`/`init` event;
- `message` from assistant text;
- `denied` from the result event's `permission_denials[]`;
- `tokens` from `usage`.

**Folder trust.** Before a TUI launch in a directory airship chose (its worktree, `--cwd` given to
`start`), the adapter sets `projects[<realpath>].hasTrustDialogAccepted = true`
in `~/.claude.json` for the real launch directory and, when it differs, for its trust root: the
repository root for a regular checkout, or the main checkout root (the parent of the shared `.git`
directory) for a linked git worktree, including when launching from a subdirectory or through a
symlink. Both keys are written because CLI versions differ in which one they check; each entry is
recorded and reversed separately. Outside git only the launch directory is trusted.
It writes atomically under a lock, only if the flag isn't already set, and records
the entry (with its previous value) in `$AIRSHIP_HOME/install.json` so that `uninstall` can reverse it
(`config.md` §8.1). Adopted panes are never pre-trusted.
Move preparation has a narrower boundary: only the exact directory created by that import is
eligible, never a parent, main checkout, home or pre-existing folder. The destination reservation
prepares trust before source freeze and retains the prior flag and publication identity in its
private journal; `created[]` contains a `trust` entry only for an owned addition. Config writes
use an owner-checked regular file, private lock, same-directory atomic replacement, directory
sync and bounded reread/retry when another writer changes the snapshot. Existing fields are
preserved; config contents are never diagnostics or journal payloads. Abort and rollback restore
only the owned flag if it is still true. Recovery records a matching publication inode even if
the flag was subsequently revoked; preparation then refuses the revocation without rewriting it.
An unchanged flag is not evidence of non-publication. An ambiguous interrupted publication fails
closed with its journal retained, including an older `skipped` marker without independent proof.
Only a durable `unpublished` receipt from a snapshot conflict before replacement permits another
attempt. Revocation and cleanup durably close preparation for the import before terminal Move
state is committed. Removal markers, including older journals, never authorize another
publication. Preparation and cleanup serialize on the import journal; cleanup remains
idempotent and retains ownership evidence. Explicit runtime config directories use their own `.claude.json`.

**Brief and skills.**
- The brief goes in through `--append-system-prompt-file`.
- Framework skills are packaged into `$AIRSHIP_HOME/state/plugins/<framework-digest>/` and loaded with
  `--plugin-dir`.
- `--add-dir <unit_dir>` lets the agent write `handoff.md` without a prompt in `ask` mode.

### 3.3 Codex

TUI, fresh:
```
codex -c developer_instructions=<toml string of brief.md> [-m <model>] [-c model_reasoning_effort=<e>]
      -c check_for_update_on_startup=false
      [-c model_context_window=<W> -c model_auto_compact_token_limit=<C>]
      [-c 'projects."<trust-root>".trust_level="trusted"'] # only when probe()["trust_override"]
      <permission argv> [<prompt>]
```
TUI, resume: the same flags, then `-c tui.resume_cwd="current" resume <sid> [<prompt>]`. With no prompt
the session resumes idle. `tui.resume_cwd` prevents the "Working directory · resume" picker.

Exec:
```
codex exec --json -C <cwd> [--add-dir <git common dir>] -o <unit_dir>/last-message.txt
           -c developer_instructions=<…> [-m …] [-c model_reasoning_effort=…] <permission argv> - < prompt.md
exec resume: codex exec resume --json -o … [-m …] -c … <permission argv (-c form)> <sid> "<continuation>" < /dev/null
```
- `exec resume` needs stdin closed, or it hangs.
- `--add-dir <git common dir>` lets a sandboxed worktree commit.
- `parse_exec_line` takes `session_id` from the first `thread.started`/session event, `denied` from
  sandbox-denied exec events, and `tokens` from `token_count`.

**Busy observations.** Codex rollout turn state comes only from `event_msg` lifecycle records:
`task_started` opens a turn; the latest `task_complete` or `turn_aborted` closes it. Other record
payloads cannot change that state. A live `• Working (<elapsed> • esc to interrupt)` indicator,
including when a tip line and the composer appear below it, means working even if the rollout
still ends in a completed turn or has not been discovered. The idle-looking composer never
outweighs either an active rollout turn or this live busy signal. Status, input readiness and tick
nudge eligibility use the same observation; an approval dialog continues to take precedence.

**TOML string.** The brief is encoded with `json.dumps(text, ensure_ascii=False)`, which is a valid
TOML basic string. It is placed in argv as `developer_instructions=<that>`. It survives compaction, which
is why Codex units keep their brief without a refresh cycle.

**Window sizing** (only when a `ctx_limit` is resolved; `None` passes no window flags and Codex compacts
at its native point):

```python
def size_window(m: ModelInfo | None, lim: int) -> tuple[int, int]:
    base = (m and m.window) or 272_000
    top  = max(base, (m and m.max_window) or base)
    pct  = (m and m.compact_pct) or 0.95
    window = min(top, max(base, int(lim / pct) + 60_000))
    return window, min(lim, int(window * pct) - 30_000)      # (model_context_window, auto_compact_limit)
```
`lim` must satisfy `50_000 ≤ lim ≤ int(top * pct) - 30_000`. Otherwise it exits 2 with the valid range.
The fallback base 272 000 is used only when the roster has no entry, and it is reported as
`window_source: "assumed"`.

**Trust.** The override names Codex's detected repository trust root, following its native
`resolve_root_git_project_for_trust` resolver (`codex-rs/git-utils/src/trust.rs`). For a normal
checkout this is the checkout root. For a linked git worktree with a shared `.git` directory,
this is the main checkout root (the shared git directory's parent), not the linked checkout's
top level or its per-worktree administrative directory. Both adapters resolve the `.git`
pointer and `commondir` relative to their containing directories and verify the administrative
backlink before selecting the main checkout. A broken or unrelated pointer falls back to the
real launch directory. Non-git directories use that directory too. Resolution stays inside
`airship/runtimes/`; it does not change the launch cwd or session/transcript paths.
An accepted launch override does not prove that the runtime honors folder trust. Move suppresses
that override. Its reservation records exclusive creation of the exact directory; an existing
folder must already have exact native trust. During destination verification the adapter reads
the native trust dialog's complete path, including wrapped lines, and canonicalizes it against
that directory. The exact `Folder access` heading may precede the indented path; no other heading
is skipped. Final-row display padding is removed while embedded spaces, including spaces at
the end of a full wrapped row, are preserved. ANSI styling, including reverse-video selection,
does not change menu identity or the selected option. Only the already-selected `Trust and continue`
option in the recognized trust menu may receive one Enter through the shared durable control path. Move, launch, pane, process,
directory, policy and conversation fences remain current on every observation and before input.
Incomplete or different paths and every other dialog refuse. The runtime saves its own decision;
Airship never writes its config. The control receipt and exact path are recorded in `created[]`
with an unknown or confirmed outcome; uncertain keys never replay. Abort and rollback cannot
safely remove a runtime-saved entry, so they retain and identify it as `cleanup: runtime_owned`.
An entry for a path that no longer exists is inert; retained recovery directories remain trusted
until the user removes the runtime entry. Native session verification remains strict after closure.

When native trust remains unresolved, Codex's trust prompt surfaces as
`blocked.kind = "trust"` (§6.3), and the remedy is `codex` run once in that directory. Airship never
writes `config.toml`.

### 3.4 Stub

`airship _stub-tui` accepts the union of both CLIs' flags that airship uses, and records them to
`<unit_dir>/stub-argv.json` so tests can assert the argv. It behaves like Claude (session id at launch,
`--settings` hooks). Directives are in §15.

`airship _stub-tui --emulate claude|codex` is a different use of the same program: the test harness
puts it on PATH as fake `claude` and `codex` binaries (`testing.md` §3.4). It then accepts that CLI's
real flags and writes that CLI's real files (Claude session records and transcripts; Codex rollouts held
open, optionally `.jsonl.zst`), so the **real** claude and codex adapters run end to end without the real
CLIs.

## 4. Session ids

Every session id that airship knows is exact. It is never guessed from recency.

| Runtime | Launched (TUI) | Exec | Adopted / observed |
|---|---|---|---|
| claude | uuid4 chosen by airship, passed as `--session-id`, confirmed by the SessionStart hook's `session_id` | same | `$CLAUDE_CONFIG_DIR` (default `~/.claude`)`/sessions/<pid>.json` → `sessionId`, for the claude pid in the pane's tree. The record must have `pid == <pid>`. If its `tmux` field is present, its `%pane` must match. |
| codex | discovered (below) by the tick or the first status poll after the first prompt | first session event on stdout | discovered (below) |
| stub | like claude | like claude | `stub-argv.json` |

**Codex discovery (`codex/session.select`):**
1. Find the codex pid in the verified pane process tree. Native descriptor inspection on macOS
   and `/proc/<pid>/fd` plus bounded `fdinfo` reads on Linux require write access, stable process,
   path and device/inode identities before and after discovery. Read-only neighboring rollouts
   never prove conversation ownership. Keep the paths matching
   `$CODEX_HOME/sessions/**/rollout-*.jsonl` or `.jsonl.zst`.
2. For each candidate, read the first line (`session_meta`). For `.zst` files, take the uuid from the
   filename and leave `thread_source` unknown. Keep the candidates where
   `thread_source != "subagent"` and `realpath(cwd) == realpath(unit cwd)`.
3. Exactly one match: that is the id. Zero or several: `None`, with
   reason `"codex session not determinable: send it a first prompt"` or `"ambiguous: N rollouts"`.
4. Zero matches are retried on every later activity observation, without a startup deadline.
   Transcript follow retries missing or ambiguous evidence every five seconds even when directory
   mtimes have not changed: rollout creation can precede an open writer or a complete metadata line.
   It refreshes successful ownership evidence at least every ten minutes as well as on directory changes.
5. Once found, both fast/full tick and status persist the id to unit state `session_id`, under the
   unit lock and only if the launch id, pane pid and prior session id still match the observation.
   Dry runs never persist discoveries. Activity's successful selection cache is scoped to the
   server/pane, runtime pid, launch id and real launch directory, and re-checked every ten minutes
   because a TUI `/new` switches files. Missing and ambiguous selections are never reused as successes.

Only the owning runtime process tree supplies candidates; neither nearby startup times nor the
newest rollout in a shared repository establish ownership. The saved launch directory takes precedence
for managed units, with realpath comparison preserving symlink equivalence and keeping linked worktrees
separate. Discovery does not use exec events for TUI sessions.

Before first input, the assigned session ID may already be present or may remain null. Neither
case proves that a native transcript exists. Only a service-owned unused fresh launch can use
adapter first-input evidence without a transcript; a resume is never converted into a fresh
conversation. An uncertain first input without an authentic session ID prevents fresh restart.
An unused launch may restart without native resume while retaining its assigned ID. The service
requires its durable fresh boundary, stops the owned original process, and asks the adapter for
bounded native-storage absence evidence. A matching file, symlink, inaccessible tree or exhausted
scan budget refuses the restart. Once authentic transcript binding occurs, only exact-session
resume is permitted. A source containing only native session metadata may accept its first input
after a complete bounded read verifies the absence of prior history. A partially read source never
gets that readiness, including after adoption or resume. Source identity and input history remain
distinct durable facts for each conversation revision.

Claude displays the body of a single user text block when its complete native value has the form
`\n\n<pasted_content id="TOKEN">\nBODY\n</pasted_content id="TOKEN">\n`, with equal nonempty
tokens of at most 64 ASCII letters, digits, hyphens or underscores. Remove one outer wrapper only;
preserve the body bytes, native event ID and source position. Prefixes, suffixes, mismatched tokens,
multiple content blocks, assistant text and near-matching literal tags remain unchanged. The receipt
reader retains the complete native value, independently of this public display projection.

**Transcript paths:**
- **claude:** `<config>/projects/<slug(realpath(cwd))>/<sid>.jsonl`, where `slug` replaces every
  non-alphanumeric character with `-`. The fixtures cover a `/tmp` → `/private/tmp` symlink and long paths.
  If that path doesn't exist, the fallback is a glob `projects/*/<sid>.jsonl`, taking the newest by mtime.
  The hook payload's `transcript_path` always wins when one is present.
- **codex:** the selected rollout path, else `sessions/*/*/*/rollout-*-<sid>.jsonl*`.

## 5. Hooks

### 5.1 Claude: the per-session settings file

`hook_settings()` returns this file, which is written to `<unit_dir>/settings.json` and passed with
`--settings`. Claude merges it with the user's, project and managed settings, and the user's own hooks
keep running alongside it.

```json
{
  "hooks": {
    "SessionStart":     [{"hooks": [{"type": "command", "command": "'<AIRSHIP_BIN>' hook claude SessionStart", "timeout": 60}]}],
    "UserPromptSubmit": [{"hooks": [{"type": "command", "command": "'<AIRSHIP_BIN>' hook claude UserPromptSubmit", "timeout": 10}]}],
    "Stop":             [{"hooks": [{"type": "command", "command": "'<AIRSHIP_BIN>' hook claude Stop", "timeout": 30}]}],
    "StopFailure":      [{"hooks": [{"type": "command", "command": "'<AIRSHIP_BIN>' hook claude StopFailure", "timeout": 10}]}],
    "Notification":     [{"hooks": [{"type": "command", "command": "'<AIRSHIP_BIN>' hook claude Notification", "timeout": 10}]}],
    "PreCompact":       [{"hooks": [{"type": "command", "command": "'<AIRSHIP_BIN>' hook claude PreCompact", "timeout": 10}]}],
    "SessionEnd":       [{"hooks": [{"type": "command", "command": "'<AIRSHIP_BIN>' hook claude SessionEnd", "timeout": 10}]}]
  },
  "skipDangerousModePermissionPrompt": true
}
```

- `AIRSHIP_BIN` is the absolute path of `$AIRSHIP_HOME/bin/airship`, so a non-login PATH doesn't matter.
- The `skipDangerousModePermissionPrompt` key is present only in `unattended` mode.
- Every Claude unit gets the file, agents included. The hooks are what make activity, notifications and
  answer relay exact.

**Hook handling rules:**
- `airship hook <runtime> <event>` reads the JSON payload on stdin. It does nothing unless verified peer ancestry and launch identity name the current unit/session, or an explicit starting session-bind transition permits it. AIRSHIP_UNIT is only a narrowing hint. A stray copy of the settings, or a user's `claude --resume` of the same id outside airship,
  is therefore inert.
- It always exits 0. A hook error is logged to `logs/airship.log` and prints nothing. A broken airship
  never breaks the user's session.
- The output is the runtime's native JSON (the `hook_response()` shapes below), never the
  `airship/v1` envelope.
- All state writes are service transactions with launch/session/revision fencing (service.md §§3, 6).

### 5.2 Event mapping

| Native event | Normalized | Service action | Native response |
|---|---|---|---|
| SessionStart | `session_start` | `state=idle, phase=""` (unless `phase=clearing`, see §9), record `session_id`, `transcript`, `pane`, `source` (`startup\|resume\|clear\|compact`). Build context: identity, handoff (on `clear`, `compact` or `resume`), units summary, open decisions, undelivered answers (response attempt committed before stdout; uncertain until exact receipt). Inject nothing while a move lease is held (`moves.md`). | `{"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"…"}}` |
| UserPromptSubmit | `prompt_submit` | `state=working, notify_type="", blocked=null`; sets `submitted_at` (used by §10) | none |
| Stop | `stop` | (1) relay undelivered answers; (2) refresh check (§9); else `state=idle`, `last_message` from payload `last_assistant_message` (fallback: transcript tail) | block: `{"decision":"block","reason":"…"}`; else none |
| StopFailure | `stop_failure` | `state=idle`, `last_error`; notification "turn failed: <error>" | none |
| Notification | `notification` | `notification_type` ∈ {`idle_prompt`, `auth_success`} → `state=idle`; otherwise `state=waiting`, `notify_type`, `blocked{source:"hook"}` with the message; notify (deduped by fingerprint) | none |
| PreCompact | `pre_compact` | `compacting_at` (status shows `refreshing`, reason "compacting") | none |
| SessionEnd | `session_end` | `reason == "clear"`: ignored, because the next SessionStart follows and may arrive first. During a move freeze, `state=frozen` and nothing else. Otherwise `state=stopped`. | none |

The answer text format and the delivery order are owned by `tmux-and-decisions.md`. The Stop-hook block
is the first channel in that order.

### 5.3 Codex and stub

- **Codex:** no hooks in v1. Codex units get their state from the rollout and the screen (§6), answers
  from the tick and `send` through the ready gate (§10), and blocked detection from `tick --fast` every
  60 s. `caps.hooks = false` makes core skip every hook-dependent path. Codex hooks stay behind a probe
  flag (`codex_hooks`, default off) until a spike confirms that hook trust persists without the
  interactive `/hooks` step.
- **Stub:** reads `--settings` and runs the listed commands with Claude-shaped payloads, exactly as Claude
  would. The command is `hook stub <Event>`. `stub.normalize_hook` and `stub.hook_response` delegate to the
  claude implementation, so CI exercises the real hook code end to end.

### 5.4 Verification spike (blocks merging the claude adapter)

On the tested CLI version, assert all of the following:
- `--settings` hooks fire, and the service observation updates, while the user's global hooks also fire;
- `--session-id` is honoured;
- a `Stop` block re-prompts;
- `SessionStart.source == "clear"` after `/clear`.

Run it once more with `allowManagedHooksOnly` in managed settings. If the hooks are blocked there,
`doctor` fails with `claude_hooks_blocked`, Claude units still run in screen-only mode (as Codex does),
and status shows `caps.refresh: false` with the reason. `--bare` is never passed, because it skips hooks.

## 6. Activity detection

### 6.1 Order of sources

| Runtime | 1 | 2 | 3 | 4 |
|---|---|---|---|---|
| claude | hook state (`state`, `notify_type`, `phase`) | `sessions/<pid>.json` `status` (`busy\|idle\|waiting\|shell`, `waitingFor`, `statusUpdatedAt`) | screen: dialog, `esc to interrupt`, pane activity < 20 s | transcript tail: question check |
| codex | rollout turn: the newest `task_started` / `task_complete` / `turn_aborted` in the last 512 KB | screen: `DIALOGS`, `esc to interrupt`, activity < 20 s | rollout `last_agent_message` / screen `• ` bullets: question check | — |
| stub | hook state | `stub-state.json` (written by the TUI) | screen | — |

`observe()` returns one `Observation`, mapped as follows:

| activity | claude | codex |
|---|---|---|
| `starting` | launched < 60 s ago and no SessionStart yet | launched < 60 s ago and no rollout and no prompt drawn |
| `needs_you` | `blocked` is set (hook Notification that isn't idle or auth, session `waiting`, or a screen dialog) | `blocked` is set (screen `DIALOGS`) |
| `working` | hook `working`, or session `busy`, or (no record and busy screen) | turn `task_started`, or (no turn data and busy screen) |
| `asked` | idle and the last assistant text ends in a question (`question_tail`) | idle and `last_agent_message` ends in a question |
| `idle` | otherwise | otherwise |
| `unknown` | pid gone but pane alive, and nothing readable | same |

Core layers on the unit-level states (`stopped`, `done`, `failed`, `refreshing`, `moving`, and
"N decisions waiting") as described in `00-architecture.md`. A hook `stopped` on a live pane falls back to
the screen.

Hook and turn-start facts are historical evidence, not a permanent working latch. The current
adapter observation reconciles them only for the same verified launch and native session with a
complete, stable transcript, a live owned process and an empty native composer. Dialogs, busy
markers, compaction and unfinished tool calls remain barriers. An authenticated native turn end
can clear working immediately; Claude's end must not precede the last activity hook. Without
that end signal, a complete transcript whose latest conversational event is an assistant reply
and an idle composer with no pane activity or activity hook for twenty seconds can clear stale
working. Partial, unavailable, conflicting or budget-deferred sources cannot establish this proof.
The raw hook remains recorded; readiness and Move use the reconciled observation. The same rule
applies during a Move lease, after cancel and after service restart, without synthesizing a hook,
native event, input receipt or transcript completeness.

**Caches** are service-owned observation projections in SQLite:
- Codex rollout per pane, keyed by `(pane_id, pid)` and re-checked after 10 min or if the file vanishes.
- Question tails keyed by `(transcript, size)`.
- Entries are dropped for panes and files that no longer exist.

### 6.2 Screen parsing (`runtimes/screen.py`, pure, fixture-tested)

- `undimmed(line)` strips SGR escapes and drops dim (SGR 2) runs. Placeholder and suggestion text is dim
  in both CLIs.
- `input_draft(screen_esc)` scans the last 25 lines bottom-up for the first line whose undimmed text,
  stripped of `│`, starts with `›`, `❯` or `>`. The rest of that line is the draft (`""` when empty).
- `busy_hint(screen)` is true when `esc to interrupt` appears in the last 12 non-empty lines.
- `last_line(screen)` is the last line that isn't box-drawing, a rule or `Pane is dead`, cut to 160 characters.
- `question_tail(text)` takes the closing sentence when the text ends in `?` after stripping markdown.

### 6.3 Blocked prompts (`dialogs.py`)

| Runtime | Detection | Kinds |
|---|---|---|
| claude | (1) Notification hook (immediate); (2) session record `status:"waiting"` + `waitingFor`; (3) screen: the last 14 non-empty lines contain `Esc to cancel` and a `❯ 1. ` option line; text = the line ending in `?` plus the line above it | `permission`, `question`, `bypass_confirm`, `trust`, `login` (`/login`, `Invalid API key`, `LOGIN` patterns) |
| codex | screen tail against `DIALOGS`: `Yes, proceed` · `Yes, just this once` · `No, and tell Codex what to do differently` · `to navigate questions` · `Type your answer` · `Trust this folder?` · `Working directory · resume` · login strings; text = the last line ending in `?` | `permission`, `question`, `trust`, `picker`, `login` |

Claude's first-launch `Accessing workspace` screen with `Quick safety check: Is this a project
you created or one you trust?` is a trust dialog. Numbered options and the unnumbered
`No, exit` / `Yes, I trust this folder` menu both feed fingerprint and operator
`dialog --choose` navigation. Selection follows display order, including refusal first.
A screen dialog overrides startup, working and unavailable transcript/session evidence and
projects `needs_you`. Without a transcript, an unrecognized screen without a composer stays
unknown rather than becoming idle. Blocked panes become eligible for observation after one
second, including when transcript file watching is active. Hooks for active sessions capture
the screen before publishing idle. Dialog key receipts preserve an absent session as an exact
fence, so initial trust choices do not require an existing transcript or native session. A
pending startup trust Enter holds automatic delivery until closure is confirmed; a native kickoff
submission updates the turn identity without superseding that pending dialog receipt.
The hold still applies when a native header is already present before Enter, so queued input
cannot supersede the pending trust receipt in the interval between screen closure and confirmation.
If the native header appears after a startup trust key but before its position or closure receipt, the authenticated
first binding associates that original receipt with the native session within the same launch
and conversation revision. It does not replay the key or infer a submitted user message. A
transcript deferred until the first user input requires no association; trust closure still
releases the original queued input through the ordinary first-input gate.

- Option lines (`❯ 1. Yes`, `2. …`) are parsed into `options[]`.
- `fingerprint = sha1(kind + "\0" + text + "\0" + "\0".join(options))`.
- A screen-detected dialog always overrides `working`. A dialog never reads as busy.
- Strings live only in `dialogs.py`, with fixtures under `tests/fixtures/screens/<rt>/<ver>/`.
  `doctor --canary` compares a live idle frame against them (`testing.md`).
- Notification fan-out, `dialog --choose` and its fingerprint check are in `tmux-and-decisions.md`.

## 7. Ready-for-input gate

`ready_for_input()` is **the only gate before airship types into a pane**. That covers `send`, answer
delivery, tick messages, the refresh request, `/clear`, `/compact`, the resume prompt after a move, and
`dialog --choose` (which has its own fingerprint check). It returns `""` or the first matching reason:

| Order | Reason string | claude | codex |
|---|---|---|---|
| 1 | `not running` | pane dead, or no runtime pid in the tree | same |
| 2 | `moving` / `refreshing` | move lease (`@airship_move`), or `phase` set (checked by core before the adapter) | same |
| 3 | `dialog open` | `blocked` is set | `blocked` is set |
| 4 | `busy` | working or compacting evidence not cleared by the complete native observation in §6.1 | turn active or busy screen, unless reconciled by §6.1 |
| 5 | `draft in input` | `input_draft()` is non-empty | same |

- `waiting` passes the gate only when `notify_type == "idle_prompt"`.
- `idle_reason()` is the same check without step 5. Moves and `wait --until idle` use it.
- A closed gate exits 5 `not_ready` with the reason in `error.code` (`not_running`, `unit_moving`,
  `refreshing`, `dialog_open`, `busy`, `draft_in_input`; `starting` while a fresh unit has not drawn its
  input box). Callers either retry or queue to the unit's outbox (`send --queue`); the tick drains the
  outbox through this same gate. This order is the one `core/delivery.ready` and
  `tmux-and-decisions.md` §3.6 use.

## 8. Context accounting

| Runtime | `ctx_tokens(transcript)` | Window |
|---|---|---|
| claude | tail-read the last 512 KB; the newest `type:"assistant"` line with `isSidechain` false and a `usage` block: `input_tokens + cache_read_input_tokens + cache_creation_input_tokens` | exact-session statusline `context_window.context_window_size`, then roster/config, then 1 000 000 for ids ending in `[1m]` (`id`) or 200 000 (`assumed`) |
| codex | tail-read the last 512 KB; the newest `token_count` event: `payload.info.last_token_usage.input_tokens`. `.zst` → `None` | exact-session `token_count.info.model_context_window`, normalized from the usable share to the full window using the roster's effective percentage (95% fallback), then roster `context_window` / `max_context_window` |
| stub | the last `@tokens N` directive | stub roster |

Before a session exists, start and model defaults share adapter context resolution using the
resolved launch model, including explicit and tier selections. Claude supplies the same
200 000 assumed window or `[1m]` window and derived 70% limit in both paths; configured windows
retain precedence. Resolving the window does not supply a model flag when no model was selected.

- `ctx_limit` comes from `config.md`'s resolution chain and is stored in unit state.
- The Claude Stop hook re-reads it from state on every Stop, so `airship set <unit> --ctx-limit` applies
  immediately.
- For Codex it is a launch flag (§3.3), so a change applies at the next restart.
- Status reports `ctx_tokens`, `ctx_window`, `window_source`, `ctx_limit` and `ctx_limit_source`. Window sources are `observed`, `roster`, `config`, `id`, `assumed` or `unknown`. `ctx_tokens: null` means
  unreadable (a compressed rollout, or no turn yet), never 0.
- Adoption and resume re-resolve the exact session's window. Fresh sessions and explicit model/provider changes do not inherit another session/model's observation. Codex resume sizing uses the observed full window so a stale roster cannot shrink it.
- Observations stay local to their session; a model ID alone does not establish another session's window. A missing/invalid observation falls back without inventing a measurement.
- When a window changes, derived thresholds are recalculated from their recorded percentage. Valid explicit token limits stay explicit; stored limits above the new ceiling are clamped. This reconciliation never requests a refresh; the next Stop compares against the corrected threshold.

## 9. Refresh cycle

Core runs the cycle (`core/refresh.py`); the adapter selects the mode through `caps.refresh_mode`.
Framework texts and the busy probe come from `frameworks.md`, with core built-ins when there is no
framework. Only units with `caps.refresh` take part.

### 9.1 `handoff` mode (claude, stub)

State fields on the unit: `phase ∈ {"", "handoff", "clearing"}`, `handoff_at`, `tries`,
`cooldown_until`, `cleared_at`, `refresh` (a manual request flag).

Automatic handoff clear currently refuses with `busy` before control input or reinjection.
It must not carry old pending or unknown input across a replacement conversation. Retained
handoff state remains inspectable. The sequence below defines the intended refresh lifecycle;
it cannot run until its control receipt and reinjection honor conversation revisions.
The read adapter classifies native conversation-changing input before admission. Claude `/clear`, `/reset` and `/new` use the authenticated clear boundary; `/resume` and `/fork` require an explicit lifecycle operation. Codex `/clear`, `/new`, `/resume` and `/fork` are refused through Send because their replacement conversation cannot currently be authenticated by a supported clear capability. Classification matches the leading command token, preserving ordinary prose that mentions a command. Clear controls cannot carry attachments. A submitted clear has a distinct persisted control receipt tied to its original owned attempt and the authenticated next conversation revision; native user text never supplies that receipt. The original native receipt window must be read completely and sealed to that next session before binding. Missing initial native source refuses a service clear before admission; it does not affect normal first-message readiness.

Authenticated native clear still binds the new ID and increments the same-launch revision;
this never resets unknown attempts, transfers old queue ownership or grants fresh-input proof.

```
Stop hook:
  answers pending            → block with the answers (always first)
  phase == "handoff":
     handoff.md mtime ≥ handoff_at → phase=clearing, state=idle; schedule a durable clear job for the unit
     else tries += 1; tries ≤ max_asks (2) → block with the request again
     else give up: phase="", cooldown_until = now + giveup_cooldown_s (1800)
  over = ctx_tokens ≥ ctx_limit and now ≥ cooldown_until and now − cleared_at > cooldown_s (600)
  (over or refresh) and phase != "clearing" and no move lease
                             → phase=handoff, handoff_at=now, tries=0; block with the request
  else state=idle

clear job (durable service phase, redacted log), up to clear_timeout_s (900):
  loop every 3 s: re-read state under the lock; move lease → phase="" and exit
                  wait for ready_for_input == "" and framework busy probe == not busy
  send clear_text() ("/clear") via send()
  wait ≤ 30 s for SessionStart(source=clear) to set phase=""; else phase="", cooldown 600 s, exit
  set refresh=false, cleared_at=now, then deliver the resume text via the ready gate

SessionStart(source=clear): inject identity + handoff.md + units + open decisions + undelivered answers
```

- **The request text** (built-in, overridable):
  "Context refresh: this session is at {k}K tokens (limit {lim}K). Write your handoff to {handoff_path}
  now (in-flight work, open PRs, blockers, open decision ids, next step), then end your turn. airship
  clears context and resumes you from it within a minute; lanes keep running."
- **The resume text** (built-in): "Context was refreshed by airship. Continue from your handoff."
- `handoff_path` is `$AIRSHIP_HOME/units/<unit>/handoff.md`. It lives outside the repo, moves carry it,
  and `--add-dir <unit_dir>` means writing it never prompts.
- The busy probe runs over **the unit's own process tree** only.
- `airship refresh <unit>` sets `refresh=true`. If the unit passes the ready gate, it also sends the
  request text immediately. Otherwise the next Stop picks it up.

### 9.2 `compact` mode (codex)

- When a `ctx_limit` is set, Codex compacts itself there, because the window was sized at launch (§3.3).
  The brief survives in `developer_instructions`, and the brief tells the agent to keep `handoff.md`
  current at natural boundaries.
- `airship refresh <unit>` sends `refresh_text()`, which is `/compact`, through the ready gate.
  A closed gate exits 5. With `--queue`, the message goes to the outbox for the tick to deliver.
- There is no clear and no re-injection. Answers reach Codex only through the gate (tick or `send`).

### 9.3 Restart

`airship restart <unit>` (and the tick's restart of exited units):
1. Regenerate `launch.sh` from the stored spec with `resume_id = session_id`, under **this host's**
   current permission mode.
2. Run `respawn-pane -k`.
3. Wait for the session to load: SessionStart(`resume`) for claude, or `ready_for_input == ""` within
   120 s for codex.
4. Send the restart message through the gate.

A verified unused launch restarts without resume, retaining any assigned ID and reporting
`resumed:false`. A missing ID without durable unused-launch proof refuses. An established or
uncertain conversation never silently becomes fresh.

## 10. Delivery

`send(server, pane, text)` types text into the agent's input box verbatim:

1. The caller passes the ready gate (§7), persists an attempt and rechecks the owned launch,
   process, pane and conversation immediately before external input. The writer checks the stored
   attempt and active input token before both paste and Enter. An authentic first binding may
   update the source and session within the captured conversation revision; replacement revisions,
   superseded tokens and changed policy or ownership refuse further input.
2. `tmux load-buffer -b airship-<unit> -` with `text` on stdin, then
   `paste-buffer -p -d -b airship-<unit> -t <pane>`. The `-p` sends a bracketed paste when the app enabled
   it (both CLIs do), so newlines inside the text don't submit early, and the text arrives byte-exact.
   Answers are never whitespace-collapsed. Composer marker padding may use a native ASCII or
   non-breaking space; that separator is matched separately from the unchanged payload.
3. Extract the current composer through the adapter's native marker and complete footer boundary.
   Exclude native marker padding and known chrome, retaining the entire input region. Compare
   display content with Unicode whitespace removed from both sides; every other character must
   match. This accommodates native wrapping, hanging indent and NBSP without predicting editor
   layout. Persisted and pasted payload bytes remain unchanged. Known collapsed-paste summaries
   belong to each adapter. A footer-shaped input line or embedded prompt marker cannot hide edits
   or select an older composer. Revalidate readiness and send Enter once after display equivalence.
   Codex status chrome requires blank separation, indentation, nonempty model and path segments,
   and nonempty additional segments separated by ` · `, including truncated task summaries.
   Its following hint may combine shortcuts with the complete warning-count and key hint grammar.
   Additional input, malformed hints and footer-shaped lines before the final footer remain draft.
   An empty composer, dim placeholder, proper expected-text prefix or busy gate with matching text
   may wait under one fixed 30-second bound, checked every 100 ms after an initial 50 ms delay.
   A visual mismatch stops only when the same extracted text persists across captures at least
   300 ms apart; a changed mismatch or intervening pending frame resets that stability interval,
   never the overall deadline. Every poll revalidates the writer-owned attempt and exact native
   pane/process. Read failure, ownership change, manual supersession and native dialogs stop
   immediately. The final native check and submit intent are serialized with service mutations;
   visual waits release that service gate so authenticated hooks and other units can progress.
   Timeout or stable mismatch retains its specific reason without Enter. Polling never repeats
   paste or Enter. Whitespace-only concurrent edits are an accepted display limitation.
4. After the final render and native identity checks, the service atomically admits one submit intent
   immediately before Enter. This records admission, not key delivery. Known earlier failure closes
   receipt attribution; uncertainty after submit intent may reconcile without another Enter.
   New native terminal attempts persist `native_whitespace_v1`. Their first eligible complete native
   user input must belong to the active receipt window under the attempt's unit, launch, conversation
   revision, authentic session, source identity, source position and timestamp fences. Each adapter
   supplies whole-message evidence separately from display truncation. The versioned rule removes
   only its known complete native paste wrapper, then compares with all Unicode whitespace removed;
   every other character must match. Queue/paste bytes and raw native evidence remain unchanged.
   This accepts undetected whitespace-only differences, including semantically different code
   indentation or word spacing. It does not establish causality beyond these recorded fences.
   An unrelated first input closes the window even if a later input matches.
   Window ownership applies to exact hook-context receipts as well as terminal input, independently
   of comparison version. A hook return intent supplies its own effect boundary; it never invents
   terminal submit proof. Legacy unknown rows without a persisted owner cannot claim later input. Native event consumption
   is unique across attempts. Hook text, idle state, a vanished draft and process liveness are
   insufficient. Existing attempts without a rule and hook-context attempts retain exact native-byte
   matching. Wrapper grammar changes require a new receipt rule version.
5. A submitted queue row remains `delivering` during the existing five-second receipt observation
   deadline. Authentic receipt changes it directly to `delivered`; expiry or terminal attribution
   failure publishes `delivery_unknown`. Durable intent prevents replay throughout the wait, and
   service restart recovers attempted input as unknown without renewing this deadline.
   Without a receipt retain delivery uncertainty; synchronous input returns `not_submitted`.
   Never retry Enter: the first submission may already have opened a dialog or a new composer.
   Leave any remaining text in the box; the caller must inspect the uncertain submission.

Explicit `send --queue` replies after durable queue acceptance and job arming. Delivery continues
asynchronously under the same gates; later native receipt or uncertainty belongs to that original
message and operation. A late receipt may settle uncertainty under its persisted rule and window
without sending input again. After submit intent, the original submission hook may mark its receipt window once;
a later native submission, input intent or control intent closes that window. First session binding
can extend only the original same-generation attempt. Service restart preserves the window.

Native bootstrap context is distinct from submitted user input. The rollout adapter recognizes
only complete input-text blocks whose structured content-item kinds are all
`agents_md.instructions` or `environments.environment_context`, with matching block count and
nonempty turn identity, and no submission metadata. It does not classify message text. Tagged
submitted text requires one `user.text` block, numeric input order and complete retained-source
proof whose message ID, turn ID and user role match the record. Partial, mixed or contradictory
metadata is a barrier. Fully untagged single-block records retain compatibility. A native
submission mirror requires an earlier whole user record with identical native text and matching
known turn identity; an orphan mirror cannot hide an intervening input. Supported world-state,
turn and token-usage records are non-input evidence.

Native input classification distinguishes submission nodes from configuration and request snapshots.
The line-oriented adapter accepts its canonical string or single-text user message; API request
snapshots and attachment/context records are not submissions. Unknown scalar metadata may pass only
without recognized input/content fields, conversation-node identity or an input-shaped type. This
field/type classification covers the adapter's canonical submission format; it does not prove that
every future schema uses the same signals. Unfamiliar formats may require an adapter update.
Recognized unknown input-bearing structures remain a barrier. Session contradictions always refuse,
including metadata.
A metadata-only prefix can be read before the first user arrives without closing its receipt window.

Receipt inspection is bounded to 1024 records, 4 MiB and 512 KiB per complete record from the
saved baseline. Complete user text is independent of the display's text cap. Multi-block or
unsupported whole inputs, invalid records, source/session contradictions and exhausted budgets
close attribution with a specific visible uncertainty reason. They cannot be skipped to match a
later input. A partial final record or unavailable source remains explicitly unknown and may be
read again without input. A complete eligible user before a later read barrier can still settle.
The reader verifies the opened file and current path identity after reading and carries the whole
record end separately from the public event's start offset.

- `interrupt()` sends `Escape`, waits 4 s, and confirms `busy` has cleared. It is used by `move --when now`
  and `--apply now`.
- Text matching the forgery pattern `(?i)\[\s*answer\b` anywhere is refused before `send()` is ever
  reached (`cli.md` §4.2). Only core's relay sends answer messages.
- This is the only transport for typed text: single- and multi-line text both go through
  `load-buffer` + `paste-buffer -p`. Hook channels carry answer text as JSON strings instead.

Native receipt inspection distinguishes typed project/environment context from submitted user
input on resumed turns as well as fresh launches. Context may carry the native non-client-authored
flag and empty tool attribution, but cannot carry a retained user source, input order or unknown
metadata. Submitted input still requires the native source, exact conversation and attempt
window, whole-message comparison and exclusive receipt ownership. Context text alone never
classifies a record or confirms a send.

## 11. Roster (service-owned cache, max age 10 min)

**codex**
1. `codex debug models` (5 s, stdin closed). On error, fall back to `$CODEX_HOME/models_cache.json`.
2. Each model becomes a `ModelInfo`: `id=slug`, `label=display_name`, `window=context_window`,
   `max_window=max_context_window`, `compact_pct=effective_context_window_percent/100`,
   `efforts=[l.effort for l in supported_reasoning_levels]`, `default_effort=default_reasoning_level`,
   `hidden = visibility != "list"`, `priority`, `sources=["roster"]`.
3. The runtime default is `model` from `$CODEX_HOME/config.toml` (read with `tomllib`), else the first
   non-hidden entry by priority.

**claude** has no listing command, so entries are merged and each one keeps its `sources`:
- `alias`: the example aliases parsed from the `--model` help text;
- `settings`: `model` and the `modelSettings` keys in the user's settings, plus `$ANTHROPIC_MODEL`;
- `observed`: distinct `message.model` values in the tails of the 20 newest transcripts, with `last_seen`;
- `config`: `models.claude.extra`.

Efforts come from `--effort (…)` in `--help` and apply to every model.

**stub** has a fixed fake roster in which every effort is valid. One entry has an assumed window, so
the UI path for that is tested.

**Never substitute.** A configured model that is missing from the roster is launched as given; the CLI
accepts it or rejects it. The unit records `model_warning: "<id> not in codex roster (fetched <t>)"`, and
`doctor` repeats the warning. Airship never picks a different model.

## 12. Sessions across hosts (called by `moves.md`)

```python
session_ref(unit, pv)      -> SessionRef      # id per §4; files to carry; pids holding them open
session_quiescent(ref)     -> ""|reason       # nothing else can still drive or write the session
export_session(ref, out)   -> {runtime, id, files[], index_line?}   # opaque bytes, read-only on the source
import_session(blob, bundle_dir, dest_cwd) -> created[]             # what abort must remove
carry_strategy(ref, dest)  -> ("resume"|"handoff"|"fresh", reason)
resume via launch/resume(spec with resume_id, prompt=None)          # argv built on the destination
verify_resumed(pv, sid, t0, size0) -> ""|reason
```

| | claude | codex |
|---|---|---|
| Files carried | `projects/<slug>/<sid>.jsonl`, sidecar dir `<sid>/`, `todos/<sid>-*.json`, `file-history/<sid>/` if ≤ 50 MB (keeps `/rewind`) | the rollout (`.jsonl` or `.jsonl.zst`) at its path relative to `$CODEX_HOME/sessions`; every sub-agent rollout whose `parent_thread_id == id`; its `session_index.jsonl` line |
| Never carried | project memory, global settings | the sqlite stores (`state_*`, `thread_history_*`), `config.toml` |
| Import | into the destination's own slug `slug(realpath(dest_cwd))`; pre-trust `dest_cwd` (§3.2) | the same relative path under the destination's `$CODEX_HOME/sessions`; append the index line if it's missing |
| Quiescent when | no live pid's `sessions/*.json` has this `sessionId`; `claude agents --json` doesn't list it (if `probe()["agents_json"]`); no verified process holds the transcript open for writing; read-only observers do not count; size and mtime are stable for 2 s | no verified process holds the rollout open for writing or owns the native `thread-writer-locks/<id>.lock` (if `probe()["thread_lock"]`); read-only rollout/lock observers do not count; `codex agents` doesn't list it on an app-server (if probed); size and mtime are stable for 2 s |
| Strategy | `resume` if the transcript exists; `fresh` if there is no session | `resume` if the rollout exists; `handoff` only when the history lives solely in the thread store or the destination's codex is below `min_version`; `fresh` if there is no session |
| Verify passes | the destination's SessionStart reports `source=resume` and `session_id == sid` (fallback: the new pid's `sessions/<pid>.json`), and `ready_for_input == ""` | the verified new runtime launch owns a writable rollout descriptor or its native writer lock, and `ready_for_input == ""` |
| Verify fails at once | a different session id, `No conversation found`, a login screen | the `Working directory · resume` picker, `Trust this folder?`, a login screen |

- `blocking_screens` are per-version regex fixtures for `login`, `trust`, `picker` and `permission`. At
  verify, a `permission` dialog passes with a warning; `login`, `trust` and `picker` fail.
- `last_step()`: the last assistant text for claude, the newest `agent_message` for codex. It feeds the
  resume prompt.
- Resume on the destination always uses the destination's permission mode and roster. The source argv is
  never copied (`moves.md` §11.6–11.7).

## 13. Adopt

The adapter supplies discovery. The flow itself is in `tmux-and-decisions.md` (in place, reparent,
release).

| | claude | codex |
|---|---|---|
| Find the agent | the first pid in the pane tree where `detect(args)` is true (a native binary or node wrapper whose argv[0] or argv[1] basename is `claude` or `codex`) | same |
| Session id | `sessions/<pid>.json` (§4); missing → refuse 6 `not_adoptable`, "claude didn't publish a session record" | `codex/session.select` (§4); zero or several → refuse 6 `not_adoptable` with the reason |
| Idle for reparent | session `status ∈ {idle, waiting}` with no dialog and no draft | turn not active, no dialog, no draft, activity ≥ 20 s |
| Settings carried to the new unit | `parse_observed(argv)`: `--model`, `--effort`, the permission flags (for display only) | `-m`, `model_reasoning_effort`, the sandbox and approval flags |
| Relaunch (reparent) | `resume()` with the per-session `--settings`, the brief if the role has one, and **this host's** permission mode | `resume()` with `developer_instructions`, the sized window and `tui.resume_cwd="current"` |
| In place, works | status, activity, ctx, last message, `send` via the gate, `wait`, move | same |
| In place, doesn't | hooks, so no refresh cycle and no Stop relay (answers go through the gate) | brief, window sizing |

Absent model and effort argv flags are unknown / runtime default, represented by null. Adoption preserves this absence through reparent and restart; adapters omit flags for null values.

## 14. Tool checks and capability probes

- **`check()`** runs `<cli> --version` (5 s), compares to `min_version` and calls
  `sign_in_status()`. The result is cached for 10 minutes. Claude uses `claude auth status
  --json`; Codex uses `codex login status` (8 s each). Only an explicit native boolean or
  status phrase is classified; unrecognized output/timeouts give `logged_in: null`.
  Airship does not inspect credential files, environment keys or keychain items for login.
  Remedies use `airship runtimes sign-in RUNTIME`. The explicit sign-in-status command
  bypasses cached login state; successful completion refreshes tool checks.

Host health checks treat Claude's native `loggedIn: true` as credential presence only: it
can survive an expired login and therefore yields unknown health, never a passing signed-in
row. `loggedIn: false` remains negative evidence. Health checks do not spend a turn or read
credentials to validate expiry. Native sign-in attempt completion retains its native status
contract independently of health classification.

### Native account sign-in

The adapter owns the native argv, help probe, output parsing and return-code validation.
Claude runs `claude auth login` in a private PTY with echo disabled. Its printed manual
OAuth URL opens on the operator's computer; the browser return code is sent to the same
native process. This works over SSH without a loopback callback tunnel. `BROWSER` suppresses
the native browser opener so Airship's app controls opening the returned URL. Codex probes
`codex login --help` for `--device-auth`, then uses `codex login --device-auth` locally and
remotely. A CLI without this support refuses with terminal guidance, without fallback to
an account/key flow that Airship would need to manage.

The runtime setup adapter and durable service job own the shared sign-in attempt lifecycle and bounded owned helper. One attempt per
runtime per host is recorded in the service writer’s append-only `runtime_sign_in` table. Each helper
claims its attempt once, checks its generation before updates, and ends within 10 minutes.
Cancellation terminates the native process group; expiry/failure/cancellation clears browser
details. Successful exit is verified with native status. The managed helper owns PTY,
private socket input, bounded incremental output, deadlines and child cleanup; only classified
fields reach state/envelopes. A return code is never written to disk, echoed, or logged.
Native tokens, API keys, credential files and account identities never enter Airship state.
URLs are limited to official authorization endpoints and reviewed query fields; arbitrary
native text is discarded. The private helper socket is removed on completion. The helper log contains only
its Airship result. `stub` supplies a synthetic device flow and a boolean completion marker,
with no credentials, runtime executable, service or tmux server.

Tool probes use the launch adapter's executable identity independently of its transcript reader.
The bundled stub probes the candidate Airship executable's `_stub-tui` version, help and synthetic
authentication status; sharing Claude transcript parsing does not require a Claude installation.

- **`probe()`** parses `--help` (and `exec --help`) once per CLI version into the service capabilities cache:

| Flag | Meaning | Used by |
|---|---|---|
| `claude.permission_modes` | the `--permission-mode` choices | §3.1 (`auto` support) |
| `claude.permission_prompts` | `--permission-prompts` exists | exec `auto` |
| `claude.effort_levels` | the `--effort (…)` list | §3.1 |
| `claude.agents_json` | `claude agents --json` parses | §12 quiescence |
| `codex.approve_for_me` | `--approve-for-me` exists | `auto` |
| `codex.trust_override` | a `-c projects."<p>".trust_level` override suppresses the trust prompt (spike result, stored per version) | §3.3 |
| `codex.thread_lock` | `thread-writer-locks/` exists | §12 |
| `codex_hooks` | Codex hooks are verified for this version | §5.3 (default off) |

- **Tested-with table.** `docs/runtimes.md` (user docs) lists the CLI versions that have fixtures.
  `doctor` warns when an installed version is newer than every fixture: "untested claude 2.x; screens may
  be misread".

## 15. Stub runtime (tests and `tour` only)

- `airship _stub-tui [claude- or codex-shaped flags] [prompt]` draws a TUI-like screen: an input line
  `❯ ` with dim placeholder text, `esc to interrupt` while it is "working", and dialog frames that use the
  same strings as the screen fixtures. With `--emulate codex` it uses the `• ` message bullet style.
- Every received prompt is appended, byte-exact, to `<unit_dir>/stub-received.jsonl`, so tests can assert
  verbatim delivery.
- It writes `stub-state.json` (`status`, `received`, `session_id`) and its transcript
  `<unit_dir>/stub-session-<sid>.jsonl`; with `--emulate codex`, a rollout with `session_meta`,
  `task_started`/`task_complete` and `token_count` events under `$CODEX_HOME/sessions`.

Directives (a line in a received prompt or a `send`). This table is the single list; `testing.md` uses it:

| Directive | Effect |
|---|---|
| `@busy N` | busy for N s (`esc to interrupt`, UserPromptSubmit then Stop) |
| `@reply TEXT` | the last assistant message is TEXT, then the turn ends (`?` at the end gives `asked`) |
| `@ask Q \| REC` | runs `airship ask --question Q --rec REC` from inside the pane |
| `@lane NAME ARGS…` | runs `airship lane …` (`lane run` under `none`) from inside the pane |
| `@tokens N` | report N context tokens (drives the refresh cycle) |
| `@handoff` | write `handoff.md` and end the turn |
| `@dialog permission\|question\|trust\|login\|bypass_confirm` | draw that dialog with real-looking highlighted rows; arrows navigate, Enter confirms (Claude also accepts digits); fire the Notification hook (claude shape) |
| `@draft TEXT` | leave TEXT undimmed in the input box |
| `@nosubmit` | ignore the next Enter (tests §10 step 5 and the claim revert in `tmux-and-decisions.md` §3.5) |
| `@spawn ARGV` | start a child process in the unit's tree (busy probe, blockers, ports) |
| `@hold` | keep the session file open (quiescence tests) |
| `@exit N` | exit with status N |

The stub implements every §12 method with plain files. That is what makes the move crash matrix
runnable in CI.

## 16. Tests (detail in `testing.md`)

- **Pure:** `screen.py` and `dialogs.py` against every fixture; `size_window` against a table (including
  the 272K fallback); effort clamping; the `parse_observed` round trip with `permission_argv` for every
  mode × unit mode × runtime; `codex/session.select` (sub-agent ignored, cwd mismatch, ambiguous refused,
  `.zst` filename id); the Claude slug fixtures.
- **Argv snapshots:** for each runtime × {tui, exec} × {fresh, resume} × {ask, auto, unattended}, assert
  that no bypass flag appears outside `unattended`, no `--model` appears when the model is null, `exec
  resume` has `< /dev/null` and no `-s`, and the TUI resume has `tui.resume_cwd` and no prompt when idle.
- **Hooks:** a stub session runs the real `airship hook stub …`. Assert the state transitions in §5.2;
  that it is inert without `AIRSHIP_UNIT` or with a mismatched session id; exit 0 on a crash; native JSON
  only on stdout.
- **Refresh:** `@tokens` above the limit, then block, then `@handoff`, then `_clear`, then SessionStart
  (clear) injection, then the resume text. No loop inside the cooldown, and give-up after 2 asks.
- **Gate:** each reason in §7 blocks `send`; a `@nosubmit` gives `not_submitted`; multi-line text arrives
  byte-exact.
- **Manual (recorded in the PR):** the §5.4 spike, a real permission dialog in `ask` mode for each CLI,
  and a Codex resume of a copied `.jsonl` and `.jsonl.zst` in a clean `CODEX_HOME`. All of it runs in a
  throwaway `AIRSHIP_HOME` and tmux socket.

---

## Cross-doc decisions made here

Other docs must agree with these:

1. **Permission modes are `ask` (default) | `auto` | `unattended`** per host (`config.md` §6 owns
   them; `cli.md` §6.2 owns the commands). `--unattended on|off` is an alias.
2. **The handoff file is `$AIRSHIP_HOME/units/<unit>/handoff.md`.** Completion is detected by mtime, not by
   a `HANDOFF-*.md` glob in the repo. The framework may only change the texts.
3. **Every unit launches through a generated `<unit_dir>/launch.sh`.** The Codex brief is inlined as a TOML
   string, so there is no `_toml-string` internal command.
4. **`send` pastes with tmux `load-buffer`/`paste-buffer -p` and confirms submission.** Text is never
   whitespace-collapsed, and an unconfirmed submit is exit 5 `not_submitted`.
5. **Codex session ids come only from exact selection** (open rollout, not a sub-agent, matching cwd).
   Ambiguous means `None` or a refusal; the earliest rollout is never picked. This applies to adopt too.
6. **Codex refresh is `compact`.** A window is sized only when a ctx limit resolves; `airship refresh` on
   Codex sends `/compact`.
7. **Package layout:** `runtimes/{claude,codex,stub}/` subpackages (each with `adapter.py`, and
   `dialogs.py roster.py session.py` for claude and codex), plus `screen.py` and `caps.py`.


## 17. Local usage

`usage(sessions)` is the sole runtime usage adapter method. Input sessions carry `session_id`
and `dir`. Return `accounts[]` and `sessions{session_id:{tokens,observed_at}}` as specified by
CLI §11. No credentials, keychain, auth files or provider requests are read or executed.

Codex reads only `sessions/**/rollout-*.jsonl` under its existing runtime root. A bounded
512 KiB tail provides `event_msg/token_count` rate-limit snapshots and `total_token_usage`;
`session_meta.creator_account_id` provides the recorded creator account where present.
Plan comes from `rate_limits.plan_type`; primary and secondary windows preserve native
lengths and resets, including quota bucket IDs. Latest timestamp wins independently per
account and quota bucket. Account labels describe recorded session creators, not verified
current sign-in. Files are rediscovered every 60 seconds during watch, and changed tails
are cached by inode, size and modification time. Compressed or absent data stays unknown.

Claude reads exact retained-session transcripts, incrementally, counting assistant-message
input, output, cache-read and cache-creation tokens. Repeated streaming records of the same
request/message count once at their maximum reported total. Token counts never estimate plan
quota utilization.

Every newly launched managed Claude session's per-unit `settings.json` also sets `statusLine`
to `airship hook claude StatusLine [--statusline-command COMMAND]`. The existing seven lifecycle
hooks remain separate. The collector reads the native stdin JSON in memory, then records only
allowlisted plan data into the service unit usage projection: `plan`, receipt `observed_at`, and
`windows[]` containing `id`, `used_percent`, `window_minutes`, `resets_at`, `observed_at`. It never
persists the original payload, token counters, credentials, account identifiers or transcript
paths. Writes use service revision-checked transactions and require the current runtime, session ID
and launch ID; missing, adopted in place, replaced or moving units are inert. Missing data does not
zero or refresh an older snapshot.

Independently of rate limits, the collector retains a sanitized `context_snapshot` containing
`session_id`, `model` (from `model.id`), positive integer `window` (from
`context_window.context_window_size`) and receipt `observed_at`. Context-only payloads are
accepted. The same identity fences apply, including to reparented units' new launches. The
core reconciles `ctx_window`, `window_source` and the threshold after collection, before
automatic refresh checks, and on status reads. The full payload is never persisted.

The [official statusline documentation](https://code.claude.com/docs/en/statusline#rate-limit-usage)
and installed runtime's statusline builder expose `rate_limits.five_hour.used_percentage` /
`resets_at` and `rate_limits.seven_day.used_percentage` / `resets_at`. These correspond to
300-minute and 10080-minute windows; either may be absent or null independently. The official
hook reference and installed common/Stop hook schemas do not expose equivalent rate-limit
fields. Lifecycle hooks are not treated as quota snapshots. `context_window.used_percentage`
is unrelated and ignored. `subscription_type` or `plan_type` is retained only if explicitly
present in the statusline payload; the documented payload currently supplies neither plan
nor account identity. Those values stay null. No auth files, tokens or provider APIs are used.

The usage adapter reads these unit snapshots, selecting the latest observation independently
per account and window without adding percentages. Unknown identities share a null identity
bucket and are never inferred from a plan or host. The source is `local_statusline`; freshness,
staleness and reset-passed handling follow CLI §11. Older units need their normal restart to
receive the wrapper; no existing runtime or global settings are modified by the usage read.

Before wrapping, settings resolution reads only `statusLine` configuration from user settings,
ancestor project/local settings, then managed settings. The original shell command is quoted
as one argument; statusline display options are retained. After collecting, Airship invokes
that command in the inherited working directory/environment, with byte-identical stdin, and
returns its stdout, stderr and exit status without an envelope or added newline. ANSI output
and trailing newlines are preserved. Collector failures and malformed payloads never prevent
chaining. An absent original command prints nothing. The runtime owns command cancellation;
Airship adds no timeout to the user's command. User configuration is read-only, and Airship
never reads credential stores or makes provider requests itself. Managed policy can prevent
the per-unit statusline override from running; in that case limits remain unknown.

The stub reads a synthetic runtime-neutral snapshot from the path returned by
`paths.usage_fixture()`, or returns an unknown account without runtime files. Usage regressions
cover healthy, near-limit, exhausted, reset-passed, stale and missing observations. The stub
`@usage JSON` directive feeds a synthetic native statusline payload to the configured wrapper
so collection and usage aggregation can be tested without a runtime account.

## 18. Custom provider capability

`RuntimeCaps.custom_providers` defaults to false. `provider_wire_apis` lists allowed
wire APIs when supported. Codex supports `responses`; stub supports `chat` and
`responses` without contacting an endpoint. Other adapters refuse with
`provider_unsupported`. `LaunchSpec.provider` contains validated nonsecret metadata;
`LaunchPlan.secret_env` maps the key environment variable to a provider id. The
launcher resolves it through Airship immediately before runtime execution.

Codex's `providers.py` builds only `-c` overrides: `model_provider`,
`model_providers.<generated-id>.{name,base_url,env_key,wire_api,http_headers,requires_openai_auth}`.
The provider id is namespaced and supplied model ids are passed unchanged. The
key never appears in config overrides, plan files, argv or native global config.
Fresh, resume, exec and exec-resume plans share these overrides. Current Codex
accepts Responses only; a Chat-only endpoint needs a Responses-compatible gateway.
See the [official config reference](https://learn.chatgpt.com/docs/config-file/config-reference).

### Session-context authentication and dialog diagnostics

Native status probes and the detached sign-in worker run through the existing managed server's
service-owned scratch panes so they share the units' service bootstrap and environment. A probe never ensures a
server or creates a pane. Without a server the caller's context is used; a failed managed-context
probe returns unknown without falling back to shell credentials. The doctor login row bypasses
the tool cache. No credential files or keychain items are inspected by Airship. Explicit sign-in
can refresh a stale account even after a signed-in check; active attempts are reused.

The `runtime.<name>.login` row in doctor and registered-host checks names the managed context
or, without a server, the calling shell context. On macOS, Claude compares `claude auth status
--json` in the managed server and calling shell, retaining only classified booleans. If they
differ, details identify which context is signed out and explain the separate stores: the login
keychain for GUI-service managed sessions and file credentials for SSH-shell sessions. Shell
status never overrides managed status; an unknown managed result is not compared or replaced.
The managed-context remedy is `airship runtimes sign-in claude --host H`. The app passes the
selected host to this same command, and the worker runs via that host's managed server without
creating a pane. Signing in without a running server uses the caller's context. Diagnostics
never start a server, read/copy credential files or inspect/print keychain contents.

Login, trust, bypass confirmation and picker detectors return only matching lines, ahead of
unrelated question text. Generic menu fallbacks use readable instructions. Full screen diagnostics
belong only to `dialog.screen_tail` (4000 characters maximum), outside fingerprints and status frames.

Native authentication errors produce `blocked.kind: "login"` and `activity: "needs_you"`,
including when the runtime leaves its composer visible. Claude recognizes `Login expired ·
Please run /login`, `OAuth token unavailable` and expired OAuth-token errors. Codex recognizes
its ChatGPT/device-code sign-in menu and native access-token refresh failures (expired, reused,
revoked or changed-account tokens). Patterns remain in each runtime's `dialogs.py`; ordinary
assistant output mentioning authentication does not create a block. Login blocks use the existing
blocked notification and the app's host-specific sign-in recovery card.

Codex error wording follows the upstream [authentication manager](https://github.com/openai/codex/blob/main/codex-rs/login/src/auth/manager.rs)
and its [sign-in menu](https://github.com/openai/codex/blob/main/codex-rs/tui/src/onboarding/auth.rs).

Claude lifecycle notices map compaction, local commands, session starts and API errors to readable
labels. Stop-hook metadata without human content is omitted; a human stop reason is preserved.
Codex compaction, interruption, error and warning fallbacks are readable labels as well.

### Command discovery

`commands(cwd: str, *, refresh: bool = False) -> dict` returns `commands[]`, `mid_message` and
optional `discovery` for the host's working directory. Rows follow the `unit-commands` schema in
`cli.md` §13. Runtime adapters own built-ins, skills, prompt discovery, visibility, order and native
invocations; core only resolves the unit. The stub returns an empty list. Metadata discovery sends
no user prompt, performs no inference and never resumes the unit. Control processes have a 12-second
deadline, bounded output, closed pipes and process-group cleanup. Successful results have a 30-second
cache in the service SQLite runtime-command cache, with explicit refresh and separate keys per runtime and cwd.

`send --draft` keeps the claim and ready gate, then types a bracketed paste with `enter=False`.
It never calls runtime submission confirmation or retries Return. This is the client route for local
TUI commands whose results and pickers live in Terminal. Normal send behavior is unchanged.
Placement waits for the same bounded adapter composer extraction as ordinary input. Its durable
confirmation records placement only, retains exact payload bytes and never acquires a native user
event ID, including if an operator later submits that draft. Unknown placement does not replay.

### Safe dialog navigation

`dialog_key(pv, choice) -> str | None` returns one Up, Down or Enter from the current highlight,
or None for unsupported structure. Core captures a fresh PaneView before every key. Selection
markers are excluded from fingerprints; wrapped labels preserve their full payload. Dialog
regions require a numbered highlight at the live bottom and a matching navigation footer when
present. Rule/box/blank lines never become reasons. Anchored login/trust/picker messages exclude
assistant transcript bullets and a subsequent live composer. A live Claude composer supersedes
stale waiting hooks/session records. Process detection recognizes direct CLI children of shells
and simple shell command wrappers, never arbitrary mentions in echo/editor arguments.

Fresh-input evidence is adapter-owned. Claude accepts its empty composer with the assigned
ID before the transcript file exists, including when startup hooks are absent or delayed.
Contradictory PID/session records, native busy state, startup tool discovery and live dialogs
prevent that evidence. Codex accepts its empty initial composer after open-file discovery finds
no rollout or earlier native output, or after a complete read of the authentic rollout finds only
session metadata. Claude likewise accepts a completely read empty or metadata-only source.
Observer settings, title, attachment/context snapshots and known metadata do not establish prior
input; actual conversation nodes and unknown input-shaped records remain history. Native session
identity is checked on every record, including observer metadata. Adapters report actual source
presence and invalid source evidence separately from a missing expected file; partial reads remain
pending and conflicting identity or lost history prevents submission.
For an established exact source, a complete read plus the current owned composer can replace a
missing startup hook after the ordinary recency gate. Active native records, authenticated working,
compaction or ended hooks and dialogs still block. A partial or contradictory source cannot replace
the hook.
The service separately verifies the unused fresh boundary or the complete authentic source;
these screen rules cannot replace the exact conversation on resume. The
20-second recency fence remains for later turns and ambiguous output; active turns and busy
markers always close the gate.

`RuntimeCaps.interrupt` defaults to false. Adapters that support turn interruption opt in;
`interrupt(server, pane)` must return within 10 seconds and must preserve the session.
The CLI holds the input claim and checks the same live pane/session until working clears.

### File-backed message context

`RuntimeCaps.file_references` and `image_references` default false. `attachment_text(text,
attachments)` formats typed host descriptors as native reference text before the normal `send`
path. Claude Code requests Read for files/images, Codex requests file reads and `view_image`
for images; the stub emits synthetic host references. Range metadata requests inclusive text
lines. Capabilities describe host-reference delivery, not direct image-input injection. Existing
TUI sessions are never restarted for startup-only image flags, and Airship never changes the
host clipboard. Runtime/model tool permissions can still refuse a file/image read.

Transcript sources include in-place adopted units. Adapters use exact observed transcript paths
when the stored session still matches, then locate files using the stored working directory and
the runtime configuration home. Missing files preserve known session IDs. Ambiguous live
ownership remains unknown rather than selecting an unrelated conversation.

## Native service boundary for launches, hooks and refresh

The service owns all mutable runtime observations, launch/session mappings, refresh phases,
provider/sign-in state and receipts. Legacy mutable JSON paths and Python interface notation
above are importer/fixture references, not native write locations. Unit launch artifacts,
per-session settings and native transcripts remain files; service.md §6 owns file publication.

Before spawning the tmux client persist immutable launch ID intent; record the client PID/start
identity as soon as it exists. Create the deterministic
unit session with AIRSHIP_LAUNCH set in the same new-session invocation; mirror @airship_launch
after verified receipt. Service.md §5 owns name uniqueness, delayed-client retry and no-session/
client-death proof before a new launch ID. Reconciliation
matches launch ID plus native process start identity and exact session ID; inconclusive spawn
is unknown and must not blindly respawn. The independent tmux owner preserves units on host
service stop/restart/upgrade. Reattach in the original authentication bootstrap context; managed
credential probes cannot fall back to a different shell. Idle policy apply without resumable
session proof leaves existing process and pending change intact.

Hooks require verified descendant identity plus current launch/runtime/session generation.
Starting/clearing may bind a session only through an explicit checked transition. Stale hooks
are inert. Under a move lease, verified current-launch UserPromptSubmit/ordinary Stop still
commit working/idle on both sides without triggering actions, so recorded turn end can release
quiesce. Expected freeze-induced Stop/SessionEnd records frozen without restart and cannot be
undone by a delayed ordinary Stop. Session-quiescence counts verified runtime writers, not
read-only transcript followers/editors; unknown write-access/lock evidence fails closed. Destination pre-go hooks
cannot inject handoff or bypass exec hold. Native lifecycle hooks exit 0, empty/inert if service
is unavailable. No mutable-file fallback. Hook request key identifies one exact invocation;
commit response-attempt intent before native stdout, then preserve DeliveryUnknown on CLI death,
partial write or disconnect. Neither repeated hook RPC nor another terminal channel may replay
uncertain response text. This intentionally tightens legacy hook delivery's loss window.
A completed write is not native receipt; exact bound native evidence may confirm later.

StatusLine is independent of collection success: chain original user command with byte-identical
stdin and preserve stdout, stderr and exit status on malformed input, unavailable service or
collector failure. No added timeout applies to that user command. Collect only sanitized usage.
Service reply deadlines bound collection without corrupting this separate chaining contract.

Refresh/answer ordering, ready gate, exact answer bytes and launch/session fencing remain
required. Never hold a DB transaction or unit claim while awaiting external framework hooks.
Runtime hooks/transcript/filesystem notifications are observations; rotation/truncation/partial
records or watcher overflow trigger bounded reconciliation rather than invented state.
Dropping an oversized or malformed complete history record leaves a persistent reader loss reason.
Unchanged polls and later valid appends cannot report complete history or unused-input readiness.
Readable later events remain available as incomplete history. A verified source reset can clear
the loss; partial trailing records remain retryable until their complete record arrives.
Acceptance scenarios and platform process-identity evidence are owned by testing.md §11.

Native managed probes use the catalogued `_runtime-helper SOCKET NONCE` process in a
service-owned scratch pane on the existing managed tmux server. The helper cannot
start a server. The service pins its kernel peer PID and process identity before
sending a bounded private request. At most four helpers run at once. Native
stdout/stderr travel through the private socket, with a byte cap and a deadline;
raw native output is never logged or persisted. Missing managed context fails
closed without a shell-context fallback. Classified tool, roster and command
results are cached in SQLite with the runtime version and at most ten minutes of
freshness. Native file reads use runtime homes obtained from that managed context.
The native model setting reader accepts top-level basic or literal TOML strings;
unsupported syntax falls back to the visible native roster priority and does not
substitute an Airship configured model. Local metadata scans have a shared entry
cap and a half-second processing budget. Terminal helpers use the platform PTY utility with echo disabled
and `/dev/null` as its recording destination.

The service retains the latest sanitized statusline usage projection per unit/runtime across
launch and native-session replacement. A replacement launch without quota fields does not erase
or refresh that observation. Retained usage reads deduplicate account windows by their own source
timestamps; removing the last retained ownership for that unit/runtime removes its saved projection.
