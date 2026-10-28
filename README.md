<picture>
  <source media="(prefers-color-scheme: dark)" srcset="brand/lockup-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="brand/lockup.svg">
  <img src="brand/lockup.svg" alt="airship" width="280">
</picture>

Run headless Claude Code and Codex agents across your own macOS and Linux hosts,
in tmux over ssh. One Python CLI handles placement, a human decisions inbox,
context refresh and moving work between machines. No daemon, relay or airship account.

## Requirements

- Python 3.12+ and tmux 3.2+ on each host.
- Claude Code and/or Codex CLI, installed and authenticated on each host that uses it.
- ssh with noninteractive key authentication for remote hosts; connection settings stay in
  your ssh config. A single local host needs no ssh connection.
- Git for worktrees and moving git workspaces. The default framework's GitHub lanes also
  need an authenticated `gh` CLI.

The optional Mac app requires macOS 15+. Building it requires a Swift 6 toolchain
and the macOS SDK (full Xcode for the app test suite and universal release builds).
The CLI has no third-party Python dependencies.

**Always-on Mac hosts:** `airship doctor` and `airship host check` check system sleep,
restart after power loss, wake for network access, FileVault and automatic login.
For a dedicated host, `sudo pmset -a sleep 0 autorestart 1 womp 1` configures the power
settings; a user must also log in after each restart for airship's services to run.
FileVault requires an unlock and prevents automatic login. These checks only advise;
laptops receive info instead of warnings.

## Install

Install the CLI:

```sh
curl -fsSL https://airship.party/install.sh | sh
export PATH="$HOME/.airship/bin:$PATH"
```

The installer verifies `SHA256SUMS`, installs the zipapp and a wrapper that pins your
Python interpreter, and initializes airship. It does not edit shell startup files;
add the PATH line to yours. Initialization installs the periodic tick and tmux service.
For a downloaded release, put `airship.pyz` and `SHA256SUMS` in one directory and pass
that directory to `install.sh --from`. The installer also accepts an HTTPS release
base URL containing those two files.

To preview the files setup will write, install without initialization, then dry-run:

```sh
curl -fsSL https://airship.party/install.sh | sh -s -- --no-init
airship init --dry-run
airship init
```

Use `airship init --no-scheduler` to manage ticks yourself. A later bare `init`
keeps that choice; `airship init --scheduler` opts back in. Initialization records
service definitions and optional integrations in `~/.airship/install.json`;
`airship uninstall --keep-data` removes recorded, unedited integrations. It refuses
to remove running units unless you explicitly request it. See
[files outside Airship's home](docs/spec/config.md#8-files-outside-airship_home-and-uninstall).

From a source checkout:

```sh
make release-artifacts PYTHON=python3.12
sh dist/install.sh --from dist --python python3.12
```

You can run the zipapp directly, too: `python3.12 dist/airship.pyz commands --json`.
Use that prefix in place of `airship` in the examples below.

## Five-minute quickstart

Try the complete workflow without credentials or an agent CLI:

```sh
airship tour --runtime stub
```

The tour creates temporary units, files and answers a sample decision, demonstrates
verbatim delivery, then cleans up. To work on a real repository, authenticate your
chosen runtime first, then run from that repository:

```sh
airship start helper --runtime claude --cwd "$PWD" --prompt "Explain this repository"
airship status
airship attach helper
# Detach with Ctrl-b, then d; the agent keeps running.
airship send helper --text "List the next three useful improvements" --queue
```

Choose `--runtime codex` to use Codex instead. Add another machine using an existing
ssh alias (replace `worker-ssh` with yours):

```sh
airship host add box-a --ssh worker-ssh
airship doctor --mesh
airship start remote-helper --runtime codex --host box-a --cwd /path/to/repo
airship status --host all
```

`host add` deploys airship to the host. Runtime installation and login remain yours.

## How it works

| Concept | Purpose |
|---|---|
| Host | A machine in the inventory, with capacity and its own permission policy. |
| Unit | A managed session: an **orchestrator** coordinates work, a **lane** runs a bounded task, an **agent** is a general session. |
| Decisions inbox | Agents ask with a recommendation; only humans answer. Answers are relayed verbatim. Lanes cannot ask. |
| Refresh | Claude saves a handoff, clears context and resumes; Codex uses a sized compaction point. Orchestrators have refresh enabled. |
| Tick | Scheduled health checks, answer/outbox delivery, restarts and framework checks. `airship tick --fast` handles the frequent checks. |

Move work with `airship move check helper --to box-a`, then
`airship move helper --to box-a`. Preflight checks capacity, workspace, runtime and
permissions before changing anything. Moves carry the workspace, session and decisions,
verify the destination, and roll back to the source when safe if they fail.
`airship evacuate box-a --dry-run` previews moving eligible units off a host;
orchestrators are excluded unless requested. See the [move specification](docs/spec/moves.md)
for recovery states and limits.

## Permissions: asks first unless you opt in

Every host starts in **Asks first** (`ask`). Claude uses `acceptEdits`: ordinary edits may
proceed, while commands outside its allowed permissions ask. Codex uses a workspace-write
sandbox with approvals on request. Permission dialogs pause work and appear as needing you;
ask mode does not mean every action needs approval.
Noninteractive lane steps report denied actions in their results instead of waiting at a prompt.

**Unattended** removes runtime approval prompts and the runtime sandbox. Agents run tools
with your user's access, including access to credentials and network services. This is a
per-host choice; airship's human-answer guard is not a security sandbox.

Inspect the change, then explicitly enable it for the named host:

```sh
airship host set box-a --permissions unattended --dry-run
airship host set box-a --unattended on --confirm "unattended box-a" --apply idle
# Return to asks-first; affected units restart when next ready.
airship host set box-a --unattended off --apply idle
airship host permissions
```

The examples apply at the next ready point. With no `--apply`, loosening takes effect at the next restart; already running units retain their old
flags until then. `--apply idle` restarts at the next ready point on the same conversation;
`--apply now` interrupts the current turn. Until a restart actually occurs, the old mode is still active; check the unit’s permission badge. In-place adopted sessions are skipped. In the Mac app, open the host’s Permissions sheet to make the same change and review its impact. An
unreachable host keeps its last received policy and is marked stale. Moves always use the
destination host's policy. **Auto-review** (`auto`) uses runtime approval review where
supported and falls back to `ask` if unavailable. See [permission modes](docs/spec/config.md#6-permission-modes-and-unattended).

## Frameworks: bring your working method

The shipped `default` framework supplies orchestration briefs, build/review/resolve/gate
lanes, tiers, runners, refresh text and tick checks. Discover its roles with
`airship role ls` and its settings with `airship framework describe`.

These are replaceable building blocks: extend selected blocks with `framework new`,
flatten a standalone copy with `framework eject`, or select your own directory with
`framework use`. `airship framework use none` keeps core sessions, decisions, refresh
and moves without the workflow. Plain command lanes work with
`airship lane run checks -- make test`. Start with the [custom framework example](docs/framework-example.md).

## Drive it from an agent or script

Run `airship guide` for instructions tailored to the caller and current setup, and
`airship commands --json` for the command/flag catalog, output schemas and `agent_safe`
metadata. Use the CLI's ready gate instead of typing directly into tmux:

```sh
airship start worker --runtime codex --worktree --json
airship wait worker --until ready --timeout 60 --json
airship send worker --text "Review the tests" --queue --json
# Bring an existing agent pane under management (use a pane from status).
airship adopt default:%7 --as existing --in-place --json
# Outside agents identify themselves and poll for a human answer.
airship ask --as nightly --question "Run the extended checks?" --rec "Run them" --json
airship decisions get "$decision_id" --wait 60 --json
```

Set `decision_id` to the returned id. Agents must never answer decisions or
invent operator messages. A human can answer in the app or use
`airship answer <decision-id> --accept --operator` from an external shell.

JSON results use an `airship/v1` envelope with `ok`, `data`, `warnings`, or an `error`
containing `kind`, `code`, `message` and `hint`. Streaming commands emit event lines before
the final envelope; the status watch continues until stopped. Commands never prompt;
`attach` is the interactive exception.

| Exit | Meaning |
|---|---|
| 0 | Success |
| 1–4 | Internal error, usage error, no capacity, not found |
| 5–9 | Not ready, refused, unreachable, partial result, ambiguous target |
| 10–13 | Move rolled back, frozen, source cleanup pending, still in progress |
| 14 | Framework error |

Handle `error.code` and the hint; do not blindly retry writes. Full shapes and recovery
rules are in the [wire protocol](docs/protocol.md) and [CLI reference](docs/cli.md).

## Models and context

With no configuration, each runtime chooses its own model. Discover available ids and
set defaults using the ids returned by your installed CLI:

```sh
airship models ls
airship models defaults
airship models use claude '<model>' --role orchestrator
airship models use codex '<model>' --role lane
airship models ctx claude 70%
airship models ctx codex auto
# Only if discovery cannot determine your chosen model's window:
airship config set models.claude.windows '{"<model>": 200000}'
```

Replace `<model>` with your choice. Add `--host box-a` for a host override or use
`start --model` / `--effort` / `--ctx-limit` for one unit. `models ctx` sets the
refresh/compaction threshold, not the model's maximum window. If a window cannot be
discovered, configure `models.<runtime>.windows` through `config set` with a JSON map
of model ids to token counts. Defaults affect future launches; use `airship set` to
change an existing unit. See [model and context resolution](docs/spec/config.md#7-models-and-context).

## Mac app

Download `Airship-<version>.dmg` from [GitHub Releases](https://github.com/marker-ai/airship/releases/latest),
open it and drag Airship to Applications. Open the installed copy and choose
**Install and set up**. The app bundles its matching CLI and installs it with one click;
you do not need a checkout. Setup checks Python and tmux and shows how to install
anything missing. Choose System, Light or Dark in Settings → Appearance.

For Homebrew, download the release's `airship.rb` cask and install the local file:

```sh
curl -fsSL https://github.com/marker-ai/airship/releases/latest/download/airship.rb -o airship.rb
brew install --cask ./airship.rb
```

The [Homebrew cask usage guide](https://github.com/Homebrew/homebrew-cask/blob/main/USAGE.md)
documents local cask paths. The cask and DMG are available once a signed release is
published; unsigned CI artifacts are for development.

The app shows hosts, decisions, permission dialogs, moves and an embedded terminal.
Menus, tooltips and the command palette show keyboard shortcuts; ⌘/ opens the reference.
These screenshots use synthetic data:

![Airship main window in light appearance](app/Preview/Main-light.png)

![Airship main window in dark appearance](app/Preview/Main-dark.png)

Build from a source checkout into a temporary destination:

```sh
make release-artifacts PYTHON=python3.12
app_dest=$(mktemp -d)
AIRSHIP_APP_DEST="$app_dest" app/build.sh --no-open
open "$app_dest/Airship.app"
```

The source build is ad-hoc signed by default. See the [app guide](app/AGENTS.md),
[design system](docs/design/system.md) and [synthetic previews](app/Preview/README.md).

## Docs and contributing

- [CLI reference](docs/cli.md) · [JSON protocol](docs/protocol.md)
- [Architecture](docs/spec/00-architecture.md) · [configuration](docs/spec/config.md)
- [Runtimes](docs/spec/runtimes.md) · [framework example](docs/framework-example.md)
- [Moves](docs/spec/moves.md) · [Mac app](docs/spec/app.md) · [testing](docs/spec/testing.md)

Read [CONTRIBUTING.md](CONTRIBUTING.md) and [AGENTS.md](AGENTS.md) before contributing.
See [releasing](docs/releasing.md) for signing and publication, and [SECURITY.md](SECURITY.md)
for private vulnerability reports. Run `make test`, `make lint-boundary`,
`make scrub`, `make e2e` and `make zipapp`; for the app, also run `swift build` and
`swift test` from `app/`. Tests use disposable homes, fake runtimes and isolated tmux
sockets. E2E artifacts are retained under `tests/e2e/out/`, with `latest` pointing to
the newest run.

## License

[MIT](LICENSE). See [third-party notices](THIRD_PARTY_NOTICES.md), including the app's
terminal dependency licenses.

Built by Marker.
