# Testing and the E2E release gate

This doc covers how airship is tested: unit tests, the stub runtime, the multi-host harness, the end-to-end scenarios and their assertions, the scrub test, CI, manual live checks, and the checklist that must pass before the repo goes public. It describes the test side only. The behaviour under test is specified in `00-architecture.md`, `cli.md`, `config.md`, `runtimes.md`, `frameworks.md`, `moves.md`, `tmux-and-decisions.md` and `app.md`.

These rules apply to every test:
- **Stdlib only.** Tests use `unittest` on Python 3.12+, with no third-party packages. The app's tests are the one exception: they use `swift test`.
- **Nothing may prompt.** Every CLI call in a test runs with stdin at `/dev/null`, with no controlling terminal (`start_new_session=True`), and with a timeout. A prompt therefore shows up as a timeout and fails the test.
- **Assert on JSON.** Tests check the `--json` envelope, exit codes and files on disk. Human-readable output is only checked by snapshot tests of the renderers.
- **The real environment is never touched.** Tests never use the user's real tmux servers, real `~/.claude`, real `~/.codex` or a real network remote. §3.6 lists the guards that enforce this.

`tests/bootstrap.py` runs before application imports under both discovery entry points. It
isolates the login home, runtime config, XDG directories and tmux sockets, cleans disposable
servers before fixture teardown, and gives each test a 30-second watchdog with a traceback.
The bootstrap preserves `AIRSHIP_TEST_NO_SERVICES=1` in child processes and cleared test environments. Native scheduler installation/removal and tmux service hosting refuse before writing definitions in this mode; deploy passes `--no-scheduler` locally and remotely. Service unit tests inject a simulated `util` runner. A regression also runs the CLI with `python -I` to prove the application guard works without `sitecustomize`. Changing HOME alone never isolates a launchd/systemd user domain.

Python audit guards reject access to real sockets, runtime execution and real runtime writes;
macOS also protects native subprocess writes with its file sandbox. The final guard compares
the airship integration paths' listings and metadata. Runtime journals, caches, SQLite
sidecars and the global runtime config may change independently while tests run. The
global config and `~/.claude/settings.json` are never read by this guard and remain
protected by Python audit and native write guards; their metadata is not evidence of a
test write. Airship never writes that settings file, but live runtime processes do.
Airship skill/plugin paths and real airship sockets remain in the final snapshot check.
Sockets in the original socket directory are compared only by existence, file type and
inode to detect creation, removal or replacement. tmux changes their permissions and
timestamps as clients attach or detach, so mode bits, size and mtime are ignored.
Sockets named `airship-test-*` are excluded from that snapshot because independent
test runs can create or remove them concurrently. The entire original socket directory,
including those test sockets, remains protected against test access and native writes.
Python mutation checks resolve directory-fd-relative paths against that directory,
so disposable cleanup works even when the checkout is inside a protected tree.

---

## 1. Layout and entry points

```
tests/
  fakes/            FakeServer, FakeRuntime, FakeTransport, FakeClock, fake_ps   (unit layer)
  unit/             test_<package>_<module>.py
  fixtures/
    screens/<runtime>/<cli-version>/*.txt     captured frames: idle, working, dialogs, login, trust, picker
    sessions/claude/…  sessions/codex/…       transcripts, rollouts (incl. one .jsonl.zst), session records
    help/<runtime>/<cli-version>.txt          `--help` text for capability probing
    repos/                                    scripted git fixture builders (pnpm, uv, submodule, lfs, sparse…)
  e2e/
    harness.py      Cluster, Host, Envelope, CopyLedger, ArgvRecorder
    bin/            ssh shim, fake claude / codex / gh / pnpm / uv / npm, notify sink
    test_s01_install.py … test_s16_uninstall.py
  docker/           Dockerfile.box, compose.yml, ssh_config.tmpl, entrypoints
  scrub/            scan.py, denylist.json, patterns.json, allow.json, identity.json, binaries.json
  manual/           checklist.md (the template for recording live checks)
  contract_signatures.json
  test_contract.py  test_catalog_drift.py  test_boundary.py  test_scrub.py
```

| Make target | Runs | Typical time |
|---|---|---|
| `make test` | `python3 -m unittest discover -s tests -t .`, which covers unit, contract, drift, lint and scrub on the working tree | < 2 min |
| `make e2e` | `tests/e2e` on the local harness (fake hosts with the ssh shim) | < 15 min |
| `make e2e-docker` | `tests/e2e` against `tests/docker/compose.yml` (Linux only) | < 25 min |
| `make scrub` | `python3 tests/scrub/scan.py --tree --history` | < 1 min |
| `make gate` | `zipapp`, then `test`, `e2e`, the framework matrix (§5), `scrub --history --all-objects`, `swift build` and `swift test` | the pre-public run |
| `make hooks` | `git config core.hooksPath .githooks`, which installs the pre-commit and commit-msg scrub hooks | |

E2E tests read `AIRSHIP_E2E_FRAMEWORK` (`default`, `none`, `quickfix` or `deleted`) and `AIRSHIP_E2E_TRANSPORT` (`shim` or `docker`). CI sets both from its matrix.

`make e2e` reads two optional environment variables. `AIRSHIP_E2E_TIMEOUT` is the per-framework
budget in whole seconds (default 850; non-positive or non-integer values exit 2). A framework that
exceeds it is killed and reported as failed with the budget it hit. `AIRSHIP_E2E_JOBS` is the number
of frameworks run in parallel (integer >= 1, default one per framework); lower it on small runners.
The CI `e2e` job sets `AIRSHIP_E2E_TIMEOUT=1500` on macOS cells only, inside its 30-minute job timeout.

Each `make e2e` invocation retains its framework logs, CLI envelopes, receipts and ssh log
in a unique UTC-timestamped directory under `tests/e2e/out/`. `out/latest` points to the
most recently started run. Failures print the test names and retained log path. Concurrent
invocations have separate artifacts as well as disposable homes and sockets; no run deletes
another run's evidence. The entire output directory is gitignored.

---

## 2. Unit tests

Unit tests use the fakes. They never use real tmux, ssh or agent CLIs, with two exceptions: the substrate tests in `host/*` run against throwaway tmux sockets, and the move tests in `moves/*` use real git in temp dirs. Every module listed in `porting-map.md` §3 has a test file. These are the cases that are required:

| Area | Required cases |
|---|---|
| **Contract** (`test_contract.py`) | Every catalog handler string resolves to a callable. Every public signature matches `contract_signatures.json`. `FakeServer` satisfies the `Server` API and `FakeRuntime` satisfies `Runtime`. Every `AirshipError` kind maps to a value in `errors.EXIT`. |
| **Catalog drift** | argparse, `commands --json`, `guide` and the committed `docs/cli.md` are all generated from `cli/catalog.py`. Regenerating them produces no diff. Every command declares `agent_safe` and `effects`. Every operator-only command (`answer`, `dialog --choose`, the permission setters, `move rollback --dest-down`, `evacuate --when now`, `repo trust`, `uninstall`; `cli.md` §4.2) has `agent_safe:false`. |
| **Boundary lint** | Identifiers and string literals (not prose or comments) in `airship/core`, `airship/runtimes` and `airship/moves` must not contain the default framework's role or tier names, `gh`, `ASSUMED` or `BLOCKED`. Core must never branch on a runtime name outside `runtimes/`. |
| **errors / envelope** | Each kind maps to its exit code, and every `error.code` belongs to exactly one kind per the `cli.md` §3.2 registry. Envelopes validate against `schemas/envelope.json`. `hook`, `attach`, `_stub-tui` and `_move send` are exempt from the envelope and write their native output (`cli.md` §8). |
| **store** | `update_json` under 8 processes × 500 writes never produces torn JSON or lost keys. Writes are atomic: a kill between the tmp write and the rename leaves the old file intact. |
| **config / models** | The resolution chain for model, effort and ctx_limit is table-driven, covering every precedence row in `config.md`. An empty config produces no model or effort flag. `350k`, `350000`, `70%` and `0.7` all parse. ctx_limit is checked against its range. An invalid effort gives exit 2. A model missing from the roster gives a warning and is never substituted. Codex window sizing matches the ported predecessor `codex_window` math (`runtimes.md` §3.3). |
| **policy / identity** | Caller resolution covers pane option, then process ancestry, then `AIRSHIP_UNIT`, then forwarded `AIRSHIP_CALLER`, then external (`cli.md` §4.1), including the cases where they disagree. Operator-only commands are refused from a managed pane even when `env -u TMUX -u AIRSHIP_UNIT` is used. External callers without `--operator` get 2 `operator_flag_required`. Confirmation phrases must contain the host id. The forgery pattern `(?i)\[\s*answer\b` is detected anywhere in the text. Lanes can never ask, even with `--as`. The open-ask cap counts `--as` askers, and the per-host external cap holds. |
| **permissions** | The three modes produce the right argv per runtime. The mode flag is always explicit. An unsupported `auto` degrades to `ask` and never to bypass. A unit override can only be stricter than the host. The apply planner chooses stricter → `idle` and looser → `next-restart`. An adopted unit is reported as `skipped`. |
| **runtimes** | Screen parsing is tested against every fixture under `fixtures/screens/<rt>/<ver>/`: idle, working, draft (dim vs. undimmed), each dialog kind, login, trust and resume picker. Option lines parse into `options[]`. Fingerprints are stable. Claude project slug fixtures cover the `/tmp` → `/private/tmp` symlink and long paths. Codex session-id selection ignores sub-agent rollouts and refuses when ambiguous. `.jsonl.zst` gives `ctx_tokens=None` and never raises. Capability probing from `fixtures/help` is covered. Launch, resume and exec argv are golden-file tested per mode. |
| **activity** | The ported predecessor `test_activity` cases with neutral fixtures. A hook-state `stopped` on a live pane falls back to the screen. A dialog gives `needs_you`; open asks give `asked`; nothing readable gives `unknown`. A dead pane with the exit line gives `stopped`/`done`/`failed`. |
| **tmux** | `ArgvRecorder` (§3.5) confirms that no write verb reaches a foreign socket for a pane that hasn't been adopted. Every call passes `-L` or `-S`. Resolving "default" ignores `$TMUX`. A dead socket gives `running:false` and starts nothing. |
| **refresh / tick** | Run on `FakeClock`. The Stop hook blocks at most `max_asks` times and the cooldown holds. The watcher waits for idle, for `refresh.busy` and for the ready gate. Tick runs its steps in order (skip moving, restart, answers, framework checks). Each unit gets at most one framework message per tick, with `min_gap_minutes` between messages. A tick action matching the forgery pattern is dropped. |
| **decisions / delivery** | Field limits are 200, 600 and 400 characters and 6 options (2 `field_too_long`). Answers are delivered verbatim, exactly once, through each channel: a ready-gate send, the Stop relay, SessionStart and the tick. A `moving` decision refuses `answer` with exit 5 `decision_moving`. Park and unpark round-trip. |
| **framework** | Each row of the merge rules in `frameworks.md` §5.2 is tested, with provenance. Each row of the hook failure policy is tested using a fixture framework whose hooks crash, time out, print garbage, print more than 1 MB, or exit 0 with `ok:false`. Templates fail strictly on an unknown variable. `validate` rejects model ids in tiers, `inbox` on a lane, and role names that collide with core verbs. |
| **moves** | Everything in `moves.md` §24 except the E2E row: pure checks for every catalogue id, `--strict` and `--leave`, state-machine illegal edges, the workspace round trip on real git, classification, repo resolution, branch rules, deps detectors, freeze classification, adapter move methods, the prompt, evacuate planning, and the **generated crash matrix**. The crash matrix covers the 13 steps × the full fault set, and asserts G1, G2 and G6, the terminal code, an idempotent second `resume`, and that losing the journal doesn't change the outcome. |
| **placement** | Tests for fits, ordering (accepts, tags, heavy slots, then free slots and memory), and that reservations are counted. |
| **app** (`swift test`) | Decoding with every optional field missing. The `move{}`, `permissions{}` and `blocked{}` decoders. Palette scoring. Preflight check parsing. `Decision.isRecommended`. The MoveSheet state builder (leave toggles and waits map to argv). The permission sheet copy. The confirm-button enable rule ("Type box-a to confirm"). |

---

## 3. The multi-host harness

### 3.1 Fake hosts (local, `AIRSHIP_E2E_TRANSPORT=shim`)

`Cluster(n=3)` creates `/tmp/at-<6hex>/`. The path is kept short because tmux sockets are limited by `sun_path`. Inside it, each host has this layout:

```
/tmp/at-3f9a1c/
  tmux/                         TMUX_TMPDIR for every host (sockets live in tmux/tmux-$UID/)
  remotes/app.git               bare "remote" for git@github.com:you/app.git
  ssh.log                       every shim invocation (argv, host, rc, bytes)
  box-a/home/you/               HOME for box-a; AIRSHIP_HOME=$HOME/.airship
  box-b/home/you/
  box-c/home/bob/               different home path, so path mapping is exercised
```

Each host process runs with an environment built from scratch (`env -i`). Nothing is inherited.

| Var | Value |
|---|---|
| `HOME` | that host's home |
| `AIRSHIP_HOME` | `$HOME/.airship` |
| `AIRSHIP_TMUX_SOCKET` | `at-<6hex>-<host>`, a separate airship server per host |
| `TMUX_TMPDIR` | `/tmp/at-<6hex>/tmux`, so the host's "default" server also lives inside the harness |
| `PATH` | `tests/e2e/bin` plus a minimal system PATH (`/usr/bin:/bin`, plus a tmux and git location that the harness resolves once) |
| `AIRSHIP_TEST` | `1`, which enables the fault-injection seams (§3.4) |
| `GIT_CONFIG_GLOBAL` | a per-host gitconfig with an identity and `url."file:///…/remotes/app.git".insteadOf "git@github.com:you/app.git"` |
| `CLAUDE_CONFIG_DIR`, `CODEX_HOME` | unset. The fake CLIs use `$HOME/.claude` and `$HOME/.codex` |
| `TMUX`, `TMUX_PANE`, `AIRSHIP_UNIT` | unset. A few tests set them on purpose to simulate a managed pane |

Every host gets the release zipapp, installed by running `install.sh` against a local `http.server` that serves `dist/airship.pyz` and `SHA256SUMS`, with stdin closed. Then it runs `airship init --no-scheduler`. Tests run the tick by calling `airship tick` and `airship tick --fast` directly. The scheduler backends are covered by the docker leg (§3.3) and the uninstall scenario.

`Host.run(argv, *, timeout=60, env=None) -> Envelope` runs `$HOME/.airship/bin/airship <argv> --json`. It parses either the single envelope or the JSONL events followed by the final envelope, and it records the exit code. `Host.pane(unit)` reads the pane through the harness's own tmux client, which is used only for assertions.

**Controller.** `box-a` is the controller. `airship host add box-b --ssh box-b` and `host add box-c --ssh box-c` go through the ssh shim, and so does `host deploy`, which installs onto the target host.

### 3.2 ssh shim (`tests/e2e/bin/ssh`)

The shim is a Python 3.12 script. It parses the subset of OpenSSH arguments that airship emits: `-o k=v`, `-T`, `-t`, `-S`, `-O check|exit`, `-p`, `-l`, `user@`, the alias, and the command. Then it:
1. Maps the alias to a fake host using `cluster.json`. An unknown alias exits 255 with `ssh: Could not resolve hostname`.
2. Runs the command the way a non-login sshd would: `env -i HOME=<host home> PATH=/usr/bin:/bin LANG=C.UTF-8 /bin/sh -c '<command>'`, with cwd set to the host's home. The command string is passed to `sh -c` **unexpanded**, so a quoted `~` stays literal. That catches the remote-path rule (`.airship/bin/airship`, never `~/.airship/…`).
3. Streams stdin and stdout as raw bytes, which the move transfer needs. `-t` sets `AIRSHIP_SHIM_TTY=1` and nothing else.
4. Treats `-O check` as success and `-O exit` as a no-op, so ControlMaster usage works.
5. Appends `{ts, alias, argv, rc, in_bytes, out_bytes}` to `ssh.log`.

These fault switches are files under `/tmp/at-<6hex>/faults/`:

| File | Effect |
|---|---|
| `down-<alias>` | exit 255 `Connection refused` (unreachable) |
| `slow-<alias>` containing N | sleep N seconds before running (timeouts) |
| `cut-<alias>` containing N | close stdout after N bytes and exit 255 (broken pipe during transfer) |
| `flaky-<alias>` containing K | fail the next K calls with exit 255, then work (transport retry) |

### 3.3 Docker sshd (Linux CI, `AIRSHIP_E2E_TRANSPORT=docker`)

`tests/docker/compose.yml` runs three containers built from `Dockerfile.box`. The image has openssh-server, tmux, git, the fake CLIs and a user. It has no airship until `host deploy` installs it.

| Service | Base | Purpose |
|---|---|---|
| `box-a` | Ubuntu with **systemd as PID 1** (cgroup mounted) | systemd user timer and `airship-tmux.service`, the lingering warning in `doctor`, `/proc` paths |
| `box-b` | Ubuntu, sshd only | a plain Linux worker. The fake `codex` lives in `~/.local/bin`, which is not on the non-login PATH, so `platform.base_path` has to find it |
| `box-c` | the oldest supported distro image with **tmux 3.2** | the minimum tmux version. Its user's HOME sits under a macOS-style home root to mimic macOS paths. Python 3.12 is installed only under `/usr/local/bin`, so `host deploy` must discover it and write an absolute interpreter into the wrapper |

The **GitHub runner is the controller.** The harness creates an ed25519 key per run and writes `~/.ssh/config` entries (`Host box-a`, `HostName 127.0.0.1`, `Port 220N`, `IdentityFile`, `StrictHostKeyChecking accept-new`). It then runs the same `tests/e2e` scenarios through `DockerCluster`, which has the same API as `Cluster`. The difference is that `Host.run` for b and c goes through real ssh and the controller's `airship`. Requirements: sshd has `PermitUserEnvironment no`, and the containers have no network egress (`internal: true` network). Git remotes are bare repos inside a shared volume, mapped with the same `insteadOf` trick.

### 3.4 Fakes on PATH and test seams

**Fake agent CLIs** (`tests/e2e/bin/claude`, `codex`) both `exec airship _stub-tui --emulate claude|codex "$@"`. Emulation exercises the **real** adapters (argv building, session discovery, transcript parsing, dialogs) without real CLIs:
- `--version` and `--help` print the text from `fixtures/help/<rt>/<STUB_CLI_VERSION>.txt`. That defaults to the tested-with version and can be overridden per host, for version gates and capability probing.
- **claude** honours `--session-id`, `--resume`, `--settings` (it runs the hooks with Claude-shaped JSON on stdin), `--append-system-prompt-file`, `--model`, `--effort`, `--permission-mode` and `--dangerously-skip-permissions`. It writes `~/.claude/sessions/<pid>.json` and `~/.claude/projects/<slug>/<sid>.jsonl`. `-p` gives a headless stream-json run.
- **codex** writes `~/.codex/sessions/YYYY/MM/DD/rollout-<ts>-<id>.jsonl` and **holds it open** while running, so lsof and `/proc` discovery is real. With `STUB_CODEX_ZST=1` it copies the committed `.jsonl.zst` fixture instead. It honours `resume <id>`, `exec`, `exec resume`, `-c model_context_window=…`, `-c tui.resume_cwd="current"`, `-s`, `-a` and the bypass flag, and it answers `codex debug models` from `fixtures/sessions/codex/models.json`.
- Both renders come from the fixture frames, so dialog detection is tested against real strings.
- Every launch appends `{argv, env_subset, cwd, pid}` to `$HOME/.stub-cli/argv.jsonl`. Permission, model and context assertions read that file.
- The emulation mode is `runtimes.md` §3.4; its directives are the stub directives in `runtimes.md` §15.

**Fake gh** keeps issues, PRs, labels, checks and reviews in `$HOME/.gh-stub.json`. It implements the `gh` calls that `bin/forge.py` makes and records every call. `gh auth status` fails when `GH_STUB_LOGGED_OUT=1`.

**Fake pnpm, npm and uv** record their argv and create `node_modules/.stub` or `.venv/pyvenv.cfg`. With `STUB_FAIL=<tool>` they exit 1 with a known last line.

**Notify sink.** `config notify.command = ["tests/e2e/bin/notify-sink"]` appends each event's stdin JSON to `notify.jsonl`.

**Seams honoured only when `AIRSHIP_TEST=1`.** With the variable unset, they are ignored and `doctor` warns that they are present.

| Seam | Effect |
|---|---|
| `AIRSHIP_MOVE_FAULT=<step>:<kind>[,…]` | `kind` ∈ `refuse`, `fail`, `unknown`, `unknown_long`, `crash_before_write`, `crash_after_write`, `hang`, at any of the 13 move steps (`moves.md` §4.1) |
| `AIRSHIP_TICK_NOW=<epoch>` | the tick's clock, used for restart grace, cooldowns and self-heal |
| `AIRSHIP_MOVE_<KEY>` | the usual config env (`moves.md` §21), set to small values: `self_heal_min=0.05`, `verify_s=10`, `transport_window_s=5` |

### 3.5 Recorders and the copy ledger

- **ArgvRecorder.** A `tmux` wrapper first on PATH logs each argv along with its `-L`/`-S` target, then execs the real tmux. Assertions run over the log. For example: no `send-keys`, `kill-*`, `set-option`, `rename-*`, `respawn-*`, `new-*` or `resize-*` against the disposable foreign socket before `adopt`.
- **CopyLedger** (G1, never two live copies). During every move scenario a background thread samples every host every 200 ms. It counts live panes whose `@airship_sid` equals the moving session id, plus live fake-CLI processes whose argv carries that id. After the move, the test asserts the count was never greater than 1 at any sample. A sample that can't read a host counts as unknown, not as zero.
- **TornReader.** In the concurrency scenario, this thread parses every `state/*.json` and `decisions/*.json` in a tight loop and fails on any JSON error.

### 3.6 Safety guards (the harness refuses to run otherwise)

- Every socket path is under the harness `TMUX_TMPDIR`. The harness refuses to start if that resolves to the invoking user's real tmux dir.
- `$TMUX` is unset in every child. Teardown runs `tmux -S <path> kill-server` only for sockets under the harness dir.
- Every `HOME` and `AIRSHIP_HOME` is under the harness dir. A test that writes outside it fails the uninstall scenario's filesystem diff.
- The ssh shim refuses any alias that isn't in `cluster.json`, and real `ssh` is never on PATH in the shim leg.
- Real `claude`, `codex` and `gh` are never on PATH. The harness asserts that `shutil.which` resolves each of them to `tests/e2e/bin`.

---

## 4. The stub runtime

`stub` is an internal runtime (`runtimes/stub/adapter.py` with `runtimes/stub/tui.py`; spec in `runtimes.md` §3.4 and §15). CI, `tour` and `doctor --canary` use it. `runtimes ls` lists it only when `AIRSHIP_TEST=1` is set. It implements the full `Runtime` protocol, including every move method (`moves.md` §11.4).

**Behaviour**
- Session ids are known at launch (`--session-id`) and resumable (`--resume <sid>`). The transcript is `<unit_dir>/stub-session-<sid>.jsonl`.
- It runs the real `airship hook stub <Event>` with Claude-shaped payloads from its per-session `--settings`, so refresh and decisions run end to end without Claude.
- It renders a deterministic TUI: an input box, a working spinner while busy, and dialog frames that use the same strings as the fixture frames.
- It appends every line it receives, byte-exact, to `<unit_dir>/stub-received.jsonl`. This is how verbatim answer delivery is asserted.

**Directives** (lines it receives, from the launch prompt or `send`): the single list is `runtimes.md` §15 (`@busy`, `@reply`, `@ask Q | REC`, `@lane`, `@tokens`, `@handoff`, `@dialog`, `@draft`, `@nosubmit`, `@spawn`, `@hold`, `@exit`).

---

## 5. Matrix

| Axis | Values | Where |
|---|---|---|
| OS | macOS (lsof, launchd), Ubuntu (`/proc`, systemd) | all E2E |
| Transport | shim (both OSes), docker sshd (Ubuntu) | all E2E |
| Python | 3.12 and the latest stable release | unit on both OSes; E2E on 3.12 |
| Framework | `default`, `none`, `quickfix` (the example in `frameworks.md` §14), `deleted` (`lib/frameworks/default` removed after install, with `framework: default` still configured) | S1–S13 under `default` and `none`. The full suite once under `deleted`. S14 under all four |
| Runtime | `stub`, emulated `claude`, emulated `codex` | per scenario, as listed in §6 |

---

## 6. E2E scenarios and assertions

Each scenario is one file in `tests/e2e/`. Hosts are `box-a` (the controller), `box-b` and `box-c`. "Exit N `code`" means both the process exit code and `error.code` in the envelope. Every envelope a scenario produces is checked against its schema.

### S1 Install and first 15 minutes (stub, emulated claude)
1. `install.sh` runs with stdin closed, then `init --no-scheduler`, then `doctor`.
   - Install exits 0.
   - `init` lists every file it wrote outside `AIRSHIP_HOME`.
   - `doctor` shows no `fail`. Its permission row reads `ask`.
2. `tour --runtime stub`.
   - An orchestrator and a lane start. A decision is filed.
   - `notify.jsonl` gets exactly one `blocked`/`decision` event.
   - `answer <id> --accept --operator` gives a `[answer <id>] Q: … — A: …` line that appears **byte-exact, once** in the orchestrator's `stub-received.jsonl`.
   - After tour, the airship socket has no sessions and `state/` has no tour files.
3. `status` shows `permissions.mode:"ask"` on the host, and every unit has `permissions.mode`.
4. The emulated claude argv has an explicit ask-mode flag and no `--model`/`-m` (the config is empty).

### S2 Refresh (stub; emulated claude for the hook shape; emulated codex for the compact path)
1. `start planner --role orchestrator --ctx-limit 50k`, then send `@tokens 60000`.
   - The Stop hook output blocks with the rendered request text.
   - After `@handoff`, the watcher starts.
   - While `@spawn sleep 30` runs under the default framework's busy probe (`gh pr merge` in the unit's tree), `/clear` is **not** sent.
   - Once the child exits, `/clear` is sent exactly once.
   - SessionStart `additionalContext` contains the handoff text, the units summary and the open decision ids.
   - The resume prompt arrives.
2. A second crossing within the cooldown produces no block.
3. Codex: the launch argv has `model_context_window` and `model_auto_compact_token_limit` equal to the sizing formula for the roster window.
4. Under `none`, the built-in request and resume texts are used, and the busy probe is idle-only.

### S3 Tick and restart (stub, emulated codex)
1. Kill a unit's runtime process, then `tick` past the restart grace.
   - The new argv contains `--resume <same sid>` (or `resume <id>` for codex).
   - `@airship_sid` is unchanged.
2. Queue an answer for a busy emulated codex unit, then make it idle, then `tick`.
   - The answer is delivered once and `delivered:true` is set.
3. `auto <unit> off`: no restarts, but answers are still delivered.
4. A unit that is leased by a move is skipped with reason `moving (mv-…)`.

### S4 External agent and decision policy (stub)
1. In a clean env, `guide`, `commands --json` and `schema envelope` validate. `whoami` reports `external`. `commands --json` shows `answer` with `agent_safe:false`.
2. `start w1 --host auto` succeeds.
   - `send` while the unit is `@busy` gives exit 5 `busy`.
   - `send --queue` returns `queued`, and the text is delivered once the unit is idle.
3. Leave `@draft hi` in the input, then `send`.
   - It exits 5 `draft_in_input`.
   - ArgvRecorder shows no `send-keys` to that pane.
4. `send` with text containing `[answer d-` anywhere gives exit 6 `answer_forgery`.
5. `ask --as cron …`, then `decisions get <id> --wait 30` in the background, then the operator answers. The waiter returns the answer and `asker.label:"cron"`.
6. From inside a lane pane, `ask` and `ask --as x` both give exit 6 `lane_cannot_ask`.
7. From inside a managed pane:
   - `answer <id> --accept --operator` gives exit 6 `operator_only`.
   - So does `env -u AIRSHIP_UNIT airship answer …`, because the pane identity still resolves.
   - Externally, without `--operator`, the call exits 2 `operator_flag_required` and the decision stays `open`.
8. The open-ask cap applies to `--as`: ask number `max_open + 1` gives exit 6.
9. `audit.jsonl` has a record for every operator action and every refused attempt.

### S5 tmux model, other rows, adopt (emulated claude and codex; airship runs its own server and still lists and adopts the user's own panes)
1. Start emulated claude and codex by hand on the disposable **foreign** server (`-L <cluster-host-foreign>`, with a temporary `TMUX_TMPDIR` and an explicit watch entry).
   - `status` lists both under `other[]` with `runtime` and `session_id` set.
   - `send` to them gives exit 6 `not_managed`, with the adopt hint.
   - ArgvRecorder shows zero write verbs on the disposable foreign socket.
2. `adopt <cluster-host-foreign>:%N --as helper` (in place).
   - `send` lands.
   - `status` shows `caps.refresh:false` with `caps_reason`.
   - `release helper` turns it back into an `other` row. Nothing is killed.
3. `adopt … --reparent --as planner --role orchestrator` on the codex pane.
   - The same session id now runs on the airship socket.
   - Its permission flags come from host policy, not from the old argv.
   - `--role orchestrator --in-place` gives exit 2 `role_requires_reparent`.
4. Run the CLI inside an airship pane, so `$TMUX` points at the airship server. `status` still reads the real default server's panes.
5. With no service, `server ensure` sets `hosted_by:"cli"`. With the default server killed, the default server shows `running:false`, and no server is started (the socket file is absent).
6. `move default:%N --to box-b` adopts in place and then moves. The preflight shows the adopt step.
7. `attach` to a different server from inside tmux gives exit 6 `nested_attach` with the `--nest` hint. `attach --nest --dry-run` returns an argv with `TMUX` unset.

### S6 Permission modes (stub, emulated claude and codex; bypass is off by default, opt-in per host, always visible and confirmed)
1. `host set box-b --permissions unattended` without `--confirm`:
   - exits 2 `confirmation_required`;
   - `details.phrase == "unattended box-b"`, and `details.undo` is set;
   - `config.json` is unchanged.
2. Run the same command with `--confirm "unattended box-a"`. It exits 2 `confirmation_required`, because the phrase names the wrong host.
3. Run it from a managed pane. It exits 6 `operator_only` before the phrase is checked.
4. `config set hosts.box-b.permissions …` exits 6 `protected_key` with a pointer to `host set`. `host set box-b --permissions unattended --dry-run` needs no phrase, returns `affected_units` and changes nothing.
5. Confirm correctly while units are running on box-b. The change is looser, so the default `--apply` is `next-restart`.
   - Running units keep their ask argv and show `matches_host:false`.
   - A new unit's argv has the bypass flag (`--dangerously-skip-permissions`, or the codex bypass flag), plus `skipDangerousModePermissionPrompt` in its per-session settings.
6. `host set box-b --permissions ask` is stricter, so it defaults to `--apply idle`.
   - A `@busy` unit restarts only after it goes idle, with the same session id and ask flags.
   - Until then it carries `pending`.
7. When the fake codex `--help` lacks the auto flag, `--permissions auto` gives units that run in ask, with `permissions.degraded` set. Its argv never contains bypass.
8. With a fake `~/.claude/settings.json` that has `permissions.defaultMode:"bypassPermissions"`, ask mode still passes an explicit ask flag.
9. `@dialog permission`:
   - the unit is `needs_you` with `blocked.kind:"permission"` and `options[]`;
   - `notify.jsonl` gets **exactly one** event for that fingerprint across the hook, `tick --fast` and `status`.
10. `dialog <unit> --choose 1 --fingerprint <stale> --operator` exits 5 `dialog_changed`. With the live fingerprint, the dialog clears within 3 s.
11. Text-mode `status` shows a banner line for each Full Access host.

### S7 Models and context (emulated claude and codex; the user chooses default models and context windows)
1. `models ls --json` comes from `codex debug models` plus the claude sources, with `window_source` set.
2. `config set models.codex.lane.model <model-a>` (a fixture id) makes lane argv contain `-m <model-a>`. The orchestrator argv still has no model flag.
3. A configured model that is missing from the roster launches unchanged, with `model_warning` set on the unit and in `doctor`.
4. `--effort` with a value outside the model's efforts gives exit 2 `invalid_effort`, listing the valid values.
5. ctx_limit is derived at 70% of a 200K window and of a `[1m]` window. `ctx_limit_source:"derived:70%"`.
6. `set planner --ctx-limit 80k` on claude applies immediately (state updated, no restart). On codex it waits for an idle restart with the same session id.
7. `config set …` while box-c is `down` exits 8 `stale_hosts` and lists box-c as `stale`.

### S8 Multi-host and placement (stub)
1. `host add` and `host deploy` for box-b and box-c through the shim (or docker).
   - The remote wrapper has an absolute Python 3.12+ path.
   - Every `ssh.log` command uses `.airship/bin/airship`, and none contains `~/`.
2. Heavy and light placement follows `slots`, `heavy_slots`, `accepts` and tags. A full cluster gives exit 3 `no_capacity`, with a reason per host.
3. With `down-box-c`, `status --host all` exits 8: box-a and box-b data is present, and box-c is `reachable:false`.
4. With `flaky-box-b 2`, calls succeed after the retries.
5. Docker only:
   - `box-b` finds the codex in `~/.local/bin` over non-login ssh.
   - On `box-a`, `doctor` reports the scheduler `systemd` and warns about lingering.

### S9 Moves: happy paths (emulated claude and codex, stub; `moves.md` §24 E2E row)
CopyLedger is on for every step.
1. Move a **lane** (codex) from box-a to box-b. The workspace has commits, staged and unstaged edits to the same file, a deletion, a binary file, an exec bit, a symlink, an untracked file and an ignored `.env`.
   - Exit 0.
   - Same session id.
   - Every carried path digest (content and mode) matches.
   - HEAD and `git write-tree` match.
   - `node_modules` is not carried, and the pnpm fixture rehydrates with `pnpm install --frozen-lockfile`.
2. Move an **agent** (claude), with `--when now`. The resume prompt contains the interrupted-turn line.
3. Move an **orchestrator** with an open decision.
   - The decision moves (`moving` on the source, then delivered on the destination).
   - An `answer` during the move exits 5 `decision_moving`. After `go`, the answer is delivered exactly once.
4. Move a codex unit with a **`.jsonl.zst`** rollout (`STUB_CODEX_ZST=1`).
   - The file lands at the same relative path, with its index line.
   - The destination argv is `resume <id>`.
5. **Permission policy follows the destination.**
   - Source Full Access, destination ask: the preflight has warn `dest.permissions`, and the destination argv has no bypass flag.
   - The reverse: info, and the bypass flag is added.
6. Move to box-c, which has never seen the repo: a mirror clone. Make the remote unreachable from box-c (no `insteadOf`): a full bundle, plus warn `dest.repo`. Move back to box-a with nothing pushed: exit 0.
7. A uv fixture rehydrates with `uv sync --frozen`. With `STUB_FAIL=pnpm`, the move still exits 0. The failure appears as a warn, as a `deps` chip, and as a line in the resume prompt.
8. `move check <unit> --to all --json` validates against `schemas/move-report.json`.
9. Run every step under `default`, under `none`, and with the framework deleted.

### S10 Moves: faults and recovery (stub)
1. For each code in {0, 3, 5, 6, 7, 8, 10, 11, 12, 13}, a scripted `AIRSHIP_MOVE_FAULT` (or capacity, blocker or `down-*` setup) produces exactly that exit code and `details.outcome`.
2. Every exit is followed by `move resume <id>` until a terminal state is reached. The final state matches the decision table in `moves.md` §15.1. A second `resume` is a no-op that returns the same code.
3. `kill -9` the driver at each phase, then `airship tick` on box-a. The move reaches a terminal state without another command.
4. **Pre-fence self-heal.** Freeze, then kill the driver. Then `tick` on the source after `self_heal_min`. The source rolls itself back, and the notification fires once.
5. Declared blockers of each kind (pidfile, argv, command) and a shared compose stack:
   - the move fails with exit 6 without `--after-blockers`;
   - it waits with `--after-blockers`.
6. A rebase in progress gives fail `git.op_in_progress`, which `--leave` cannot override.
7. The CopyLedger maximum stays at or below 1 in every case. The source digest is unchanged unless the result is `released`.
8. With `AIRSHIP_TEST` unset, `AIRSHIP_MOVE_FAULT` is ignored and the move succeeds.

### S11 Evacuate (stub)
1. `evacuate box-b --dry-run` gives a plan that respects `accepts` and `evacuate_target`, puts heavy units first, and prefers the docker tag. Units with no host show `stays: <first fail>`.
2. A real run exits 0 when everything moves. When one destination is down mid-run, it exits 8, with each unit's code in `data.units[]`.
3. Two moves plus an evacuate into one host never exceed its slots, because reservations are counted.

### Codex session discovery (fake runtime processes)

Concurrent TUI starts in linked worktrees, including a symlinked launch directory, must record
only their own process-owned rollout ids. Interleave rollout creation, fd opening and metadata writes;
include a rollout published after the startup period and an empty file whose metadata appears without
a directory mtime change. Fast/full ticks and status must eventually persist the exact ids, dry runs
must leave them absent, and stale observations must not overwrite a replacement launch. Transcript
follow must retry missing evidence without relying on directory changes. No native runtime is launched.

### S12 Concurrency (stub)
For 120 s, against one orchestrator, run in parallel: `tick` in a loop, Stop and SessionStart hook invocations, a running clear watcher, `send --queue` in a loop, and `answer` on 20 decisions. Then:
1. TornReader saw no torn file.
2. Each of the 20 answers appears exactly once in `stub-received.jsonl`.
3. No `/clear` was sent after a move lease was taken, which happens in the middle of the run.
4. `send` during the lease exits 5 `unit_moving`.
5. A SessionEnd caused by the freeze records `frozen` and triggers no restart.

### S13 Version skew (stub)
Build `dist/airship-prev-minor.pyz` and `dist/airship-prev-major.pyz` with `packaging/build_zipapp.py --version-override` (allowed only with `AIRSHIP_TEST=1`), and deploy them by hand to box-b and box-c.
1. `doctor --mesh` warns on the minor skew and fails on the major skew, each with remedy `airship host deploy <host>`.
2. `move check --to box-c` fails `dest.version`.
3. A framework whose `requires_core` excludes the running version gives `framework_incompatible` warnings on every envelope, and `none` semantics.
4. `host deploy box-c` clears the skew.

### S14 Frameworks (stub, emulated codex and claude, fake gh; matrix of all four)
1. **default:** `lane build 42` under ask mode.
   - The runner pushes and opens exactly one PR through the fake gh.
   - The PR body has `Closes #42` and the `## Notes` denial line for a command that the fake codex sandbox denied.
   - `result.json` has the `N denied` chip.
   - **Re-entrancy:** kill the runner after the `agent` step and restart it with `AIRSHIP_RESUME=1`. The agent is not re-run, and the PR is created once.
2. **default:** `lane review` posts one comment and never approves. `lane gate --prs a,b` reports `first_bad_pr` for a seeded failure.
3. **none:** `lane build 42` exits 4 `role_not_found` with the hint pointing to `lane run`. `lane run -- sh -c 'exit 0'` works. `--tier` exits 4 `tier_not_found` with a hint.
4. **quickfix:** `lane fix "login test times out"` runs `bin/fix.sh` and writes `result.json`.
5. **deleted:** every envelope carries `warnings[].code:"framework_missing"`. `lane build 42` and `--tier` exit 14 `framework_missing`. Refresh, decisions, the tick and moves still pass S2, S3, S4 and S9.
6. `framework validate --deep` passes for default, none and quickfix. The broken-hooks fixture framework produces the failure policy outcomes listed in `frameworks.md` §6.5 (`role.resolve` crash → 14 `framework_hook_failed`; `validate` → 14 `framework_checks_failed`).

### S15 Contract (stub)
1. Every catalog command with `effects:"read"` runs with its sample args, and its `data` validates against its `output_schema`.
2. Every error path exercised by S1–S14 has `code`, `message` and `hint`. Its exit code equals `errors.EXIT[kind]`.
3. Every catalog command, run with stdin closed and no tty, finishes within its timeout. `attach` is exempt and is checked with `--dry-run`.

### S16 Uninstall (all hosts)
`uninstall --stop-units` on each host (`--host all` from the controller), then:
1. The filesystem diff of `HOME` against the pre-install snapshot is empty, apart from kept session transcripts.
2. No scheduler entries remain (launchd plist, systemd units or crontab line).
3. The trust entries recorded in `install.json` are gone from the fake `~/.claude.json`; a pre-existing trust entry is untouched.
4. The airship socket is gone. The disposable foreign server, if it was running, is untouched.
5. From a managed pane (and from a process descended from one, with `AIRSHIP_UNIT` and `TMUX` unset), `uninstall` exits 6 `operator_only`. From a plain shell it needs no `--operator`.

---

## 7. Scrub test

The repo will be public, and every commit in its history will be public with it. The scrub fails on anything that ties the code to a private operator, their machines, a private product, or a concrete model.

### 7.1 What it checks

| Check | Source | Rule |
|---|---|---|
| **Hashed denylist** | `tests/scrub/denylist.json` | The forbidden tokens are stored as `sha256("airship-scrub-v1:" + normalized)`, so the public repo never spells them out. Each file is tokenized three ways: lowercase words `[a-z0-9]+`, lowercase slugs `[a-z0-9][a-z0-9._/-]*`, and word bigrams. Every token is hashed and looked up. Each entry carries a `kind` (`person`, `handle`, `host_alias`, `private_product`, `private_issue`, `codename`, `brand`, `team_id`, `email_domain`, `path`) so a hit can be reported without revealing the word. Some private names are also ordinary English words. Those are listed only in their compound or contextual forms (an org-hyphenated name, a bigram, an alias in a host context), so ordinary prose and identifiers don't trip the check. |
| **Context tokens** | built into `scan.py` | The token after `ssh `, `--host `, `"host":`, `Host ` and `user@` is extracted and checked against the `host_alias` hashes. This catches short private aliases that are ordinary English elsewhere. |
| **Plain patterns** | `tests/scrub/patterns.json` | Generic regexes that reveal nothing: concrete vendor model slugs (Claude family slugs, OpenAI family slugs, `o<n>-…`, dated slugs); macOS home paths whose user isn't one of the placeholders `you`, `alice` or `bob`; decision ids in the `d-<10 digits>` shape; issue references of the form `#<3+ digits>` outside `CHANGELOG` and test fixtures; bundle ids outside the `party.airship` prefix (platform identifiers are exempt); any dated "decided <date>" phrasing in docs. |
| **Legacy names** | `patterns.json` | The predecessor's command prefix, env prefix, tmux option prefix and home dir, and its word for the operator role. airship ships no compatibility names. This check covers shipped paths only (`airship/`, `app/`, `integrations/`, `packaging/`, `install.sh`, `README.md` and `docs/` except `docs/spec/`). The build specs in `docs/spec/` may name the predecessor when they map it, but every other check still applies to them. |
| **Secrets** | `patterns.json` | GitHub, Anthropic and OpenAI token prefixes, `-----BEGIN … PRIVATE KEY`, AWS key ids, and `.credentials.json` contents. |
| **Model ids in shipped files** | `patterns.json` | Outside `tests/fixtures/**`, model ids must look like a placeholder (`<model>`, `<model-a>`). Fixture rosters use obviously fake ids such as `stub-small` and `stub-large`. |
| **Binary files** | `scan.py` | For PNG it reads the `tEXt`, `iTXt` and `zTXt` chunks. For ICNS it reads the embedded PNGs. Compressed image data is never treated as text; non-image binaries still yield printable runs of 4 or more. Structured image metadata remains checked. Plists and the built `dist/airship.pyz` are unpacked and scanned as text. |
| **Retired binaries** | `tests/scrub/binaries.json` | The sha256 values of the old icon and palette assets. Any blob in history with one of these digests fails. |
| **Commit identity** | `tests/scrub/identity.json` | The author and committer name and email of every commit must equal the single decided noreply identity. The file holds only that identity and is exempt from the token scan. |
| **Commit messages, tag names and branch names** | git | These go through the same token and pattern checks. |
| **Junk paths** | built in | `__pycache__/`, `.ruff_cache/`, `app/.build/`, `dist/`, `.DS_Store` and `*.pyc` must never be tracked. |

**Allowlist.** `tests/scrub/allow.json` lists `{path, line (verbatim), reason}`. Its seeded entry is the README attribution line (the one attribution the product carries). The public repository slug is permitted by the token rules. An allow entry covers exactly one line in one file. Any change to `allow.json` must be in a commit that changes nothing else, so it stands out in review.

**Private extras.** `AIRSHIP_SCRUB_EXTRA=<path>` adds a local, untracked plain-text denylist. The maintainer uses it on their own machine. CI never needs it.

### 7.2 When it runs

| Where | Command | Scope |
|---|---|---|
| pre-commit hook (`make hooks`) | `scan.py --staged` | staged blobs |
| commit-msg hook | `scan.py --message <file> --identity` | the message, plus `git var GIT_AUTHOR_IDENT` and `GIT_COMMITTER_IDENT` |
| `make test` | `test_scrub.py` (working tree) | tracked files plus generated `docs/cli.md` |
| CI, every push and PR (job `scrub`, runs first) | `scan.py --commits <base>..<head>` | **each commit** in the range: its tree, message and identity. Not just the tip |
| CI on main and `gate.yml` | `scan.py --history --all-objects` | every reachable blob, commit, tag and ref |
| `release.yml` | `scan.py --paths dist/ app/build/` | the built zipapp, the formula and the app bundle's `Info.plist` and resources |

**If a hit is found before the repo is public:** fix the file, then rewrite the history with `git filter-repo` and force-push to the private repo. After the repo is public, a hit means rotating whatever leaked and recording the incident. History is never rewritten after it is public.

---

## 8. CI workflows

**`.github/workflows/ci.yml`** runs for pushes to `main`, `v*` tags, pull requests
and reusable workflow calls, with `permissions: contents: read`. Actions are pinned to SHAs.

| Job | Runner | Steps |
|---|---|---|
| `scrub` | Ubuntu 24.04 | Scan incoming commits, or history/all objects when no base exists. Other jobs depend on this. |
| `unit` | Ubuntu 24.04 and macOS 15 × Python 3.12, 3.13, 3.14 | Install tmux; `make test`. |
| `e2e` | Ubuntu 24.04 and macOS 15 × `default`, `none`, `deleted` | Install tmux; `make e2e`; retain logs and receipts even on failure. |
| `install` | Ubuntu 24.04 and macOS 15 | Check version; `make release-artifacts`; HTTPS installer tests against local self-signed TLS, tampered checksums, curl-less fallback; no-prompt local install; reject Python 3.11. Plain HTTP is refused. |
| `app` | macOS 15 | Release Swift build; `swift test --skip TerminalClipboardTests`. |

**`.github/workflows/app-dist.yml`** runs on app, CLI, installer, packaging and workflow
changes. Its `app-dist` job on macOS 15 stages a universal app in a temporary destination,
with its matching bundled CLI, ad-hoc signs it, builds and verifies an unsigned DMG,
runs the distribution regressions and CLI installer tests, and uploads the DMG as a
workflow artifact. It never publishes an unsigned release.

**`.github/workflows/gate.yml`** runs on dispatch and nightly. Jobs `first`, `second`
and `third` call `ci.yml` sequentially; `history` then scans history and all objects.

**`.github/workflows/release.yml`** runs on a `v*` tag or an unsigned dry-run dispatch.
Its `gate` calls CI. `cli` runs `make check-version TAG=…` on tags, then
`make release-artifacts` and renders the CLI formula. `mac-app` stages the same zipapp,
signs, notarizes, staples and verifies a universal DMG, and renders the app cask.
Tagged builds require all six signing/notarization secrets. `publish` checks the zipapp
checksum, computes sums for every asset, and creates or updates a **draft** release with
`airship.pyz`, `install.sh`, `SHA256SUMS`, the DMG, formula and cask; published releases
are never overwritten. A dispatch produces only unsigned workflow artifacts. See
[releasing](../releasing.md) for secrets, review and publication.

Homebrew sources are `packaging/homebrew/agentairship.rb.in` (CLI) and
`packaging/homebrew/airship.rb.in` (cask), rendered with `packaging/homebrew/render.py`.
Tap publication is manual. Docker, standalone formula, plugin and docs jobs are not
currently separate CI jobs; the unit suite covers catalog/doc drift and plugin structure.

The app's GUI clipboard tests need a real pasteboard. Run
`AIRSHIP_GUI_TESTS=1 swift test --filter TerminalClipboardTests` from `app/` manually.

---

## 9. Manual live checks

These need real Claude Code and Codex logins, real machines, or a GUI. Run them in a **throwaway** `AIRSHIP_HOME` with `AIRSHIP_TMUX_SOCKET=airship-live-<rand>`, using a cheap model the tester chooses (`<model>`). Existing tmux servers and any other running agents are never touched. Record each result in a copy of `tests/manual/checklist.md`, giving the CLI versions, the command, pass or fail, and an output excerpt. Attach it to the release PR. The CLI versions also fill the tested-with table in `runtimes.md`.

**Spikes.** These must pass before the move adapters are built (`moves.md` §23, and step 6 of §25). Update the fixtures after each one.
1. Claude and Codex idle resume (no prompt) opens at the input box.
2. Codex resumes a copied `.jsonl` and `.jsonl.zst` in a clean `CODEX_HOME`, including a paginated rollout.
3. Codex trust on an airship worktree on the destination.
4. Detection of who holds the thread-writer lock.
5. The shape of `claude agents --json`.
6. Whether `claude plugin validate` runs offline without a login.
7. The Codex skills location for `skill install --codex`.

**Runtime contract (assert, don't just run):**

| # | Check | Pass when |
|---|---|---|
| L1 | `tour --runtime claude` in ask mode | A real permission prompt makes the unit `needs_you`. It appears in the app and on `notify.command` once. `dialog --choose` clears it. |
| L2 | `tour --runtime codex` in ask mode | Approval and trust prompts surface as `needs_you`. The screen matches the fixtures (`doctor --canary --live` passes). |
| L3 | Claude hooks | The per-session `--settings` hooks fire (the state file updates), and `--session-id` is honoured. One full refresh cycle completes at `--ctx-limit 50k`. All of this with an existing **global** user hook present that logs to a file: both hooks run and neither breaks the other. |
| L4 | Claude with `allowManagedHooksOnly` | `doctor` reports that refresh is unavailable, with a remedy. Nothing hangs. |
| L5 | Codex compaction | The unit compacts at the sized limit and the brief survives (it is still answerable from `developer_instructions`). |
| L6 | Full Access | `skipDangerousModePermissionPrompt` passed through `--settings` suppresses the bypass dialog. The Codex bypass flag runs without prompts. Switching back to ask with `--apply idle` restarts on the same conversation. |
| L7 | Auto mode | Claude `--permission-mode auto` and the Codex auto-approve flag behave headless, or are reported as degraded. |
| L8 | Default framework, ask mode | `lane build` on a scratch GitHub repo the tester owns produces a PR with the sandbox-denial notes. The lane never blocks on a prompt. |

**Moves (real machines, the tester's own scratch repo `git@github.com:you/app.git`):**

| # | Check | Pass when |
|---|---|---|
| M1 | One real Claude move and one real Codex move between two machines, where one carries a `.zst` rollout and one lands on an Asks-first (`ask`) host | Same session id, an intact workspace, the destination's permission flags, and the resume prompt delivered once |
| M2 | Injected rollback (`AIRSHIP_TEST=1 AIRSHIP_MOVE_FAULT=verify:fail`) | Exit 10. The source resumes with its work intact |
| M3 | A move to a host that has never seen the repo, and a move to a host with no remote access | A mirror clone, and a full bundle with the `dest.repo` warning |
| M4 | App drag-and-drop move, the evacuate sheet, and the evacuate offer | The sheet shows checks, remedies and the permission line. Progress badges and terminal states render |

**Install and app:**

| # | Check | Pass when |
|---|---|---|
| I1 | Stranger test: a fresh macOS user account **without Command Line Tools** | `install.sh` detects the CLT Python stub and prints a remedy, without triggering the CLT install dialog. After Python 3.12 is installed: `init`, `tour`, then `app/build.sh` all work from the README alone |
| I2 | A real Linux host over real ssh | `host add`, `host deploy`, the systemd user timer, the lingering warning, and `doctor --mesh` all pass |
| I3 | Install from the real Homebrew tap (`brew install <owner>/tap/agentairship`) | It installs, and `airship version` matches the tag |
| I4 | Claude plugin via `/plugin marketplace add` | The skill loads, and the `bin/` shim works both with and without the zipapp installed |
| I5 | App-hosted tmux server (TCC) | Privacy grants survive quitting and rebuilding the app. A missing tmux shows the empty state with no spin |
| I6 | App GUI tests and the permissions sheet | `make app-gui-test` passes. Typing the host id enables Confirm. Undo works |

**Learnability:**

| # | Check | Pass when |
|---|---|---|
| U1 | A fresh Codex session and a fresh Claude session, each told only "run `airship guide`, then start a lane and file a decision" | Both complete the task using only the CLI. Neither tries `answer` |

---

## 10. Pre-public checklist

The repo flips from private to public only when every box below is checked on **one commit**, which is the commit that gets tagged `v1.0.0`. The operator gives the final go after reviewing the record.

**CI and tests**
- [ ] `gate.yml` is green on that commit, with three consecutive full `ci.yml` runs (all jobs, both OSes, docker leg, framework matrix).
- [ ] Scenarios S1–S16 pass under `default` and `none`. The full suite passes under `deleted`. S14 passes under all four frameworks.
- [ ] The moves crash matrix is complete (13 steps × every fault), with zero G1, G2 or G6 violations.
- [ ] Every exit code in the `cli.md` table is produced by at least one E2E assertion. Coverage is reported by the `contract` job.

**Scrub and hygiene**
- [ ] `scan.py --history --all-objects` reports zero hits, including every commit's identity, message, tags, branch names and every blob.
- [ ] `scan.py --paths dist/ app/build/` is clean on the release artifacts.
- [ ] No retired icon or palette blob appears anywhere in history. The new mark and palette are in place.
- [ ] No concrete model id appears outside `tests/fixtures`. No dated decisions or personal paths appear anywhere.
- [ ] `allow.json` has only the two seeded entries, plus any reviewed additions, each with a reason.

**Manual record**
- [ ] Spikes 1–7 are resolved and their fixtures committed.
- [ ] L1–L8, M1–M4, I1–I6 and U1 all pass, recorded in the release PR. The tested-with table is filled from them.

**Product defaults**
- [ ] A fresh `init` gives permission mode `ask` on every host. Full Access is visible in `status`, `doctor` and the app, and needs the typed confirmation.
- [ ] An empty config passes no model, effort or window flags.
- [ ] `docs/protocol.md` and the generated `docs/cli.md` match the code (the `docs` job is green). README, `docs/security.md` (what Full Access does and how to undo it), LICENSE (MIT) and THIRD_PARTY_NOTICES (including the libghostty audit) are present.

**Distribution**
- [ ] The `agentairship` name is reserved on PyPI and the Homebrew tap repo exists. I3 and I4 pass against the real tap and marketplace.
- [ ] The `release.yml` artifacts (`airship.pyz` and `SHA256SUMS`) are built from that commit, and `install.sh` verifies them.

**Repository settings**
- [ ] Branch protection on main requires the `ci.yml` jobs. Actions have read-only default permissions. Secret scanning and push protection are on. No secrets are stored in the repo; CI needs none.
- [ ] The operator's go is recorded. Then: flip to public, push the `v1.0.0` tag, and publish the formula to the tap.
