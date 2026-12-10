<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="brand/lockup-dark.svg">
  <img src="brand/lockup.svg" alt="airship" width="280">
</picture>

Run Claude Code and Codex agents across your own machines, from one CLI and a native Mac app.

[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
[![Platforms: macOS and Linux](https://img.shields.io/badge/platform-macOS%20%7C%20Linux-lightgrey)](#install)
[![Rust 1.99](https://img.shields.io/badge/rust-1.99-orange?logo=rust)](rust-toolchain.toml)
[![Swift 6](https://img.shields.io/badge/swift-6-F05138?logo=swift&logoColor=white)](app/AGENTS.md)
[![Runtimes: Claude Code and Codex](https://img.shields.io/badge/runtimes-Claude%20Code%20%7C%20Codex-D97757)](#five-minute-quickstart)
[![PRs welcome](https://img.shields.io/badge/PRs-welcome-brightgreen)](CONTRIBUTING.md)

**[English](README.md)** · [简体中文](docs/i18n/README.zh-CN.md) · [繁體中文](docs/i18n/README.zh-TW.md) · [日本語](docs/i18n/README.ja.md) · [한국어](docs/i18n/README.ko.md) · [Español](docs/i18n/README.es.md) · [Português](docs/i18n/README.pt-BR.md) · [Deutsch](docs/i18n/README.de.md) · [Français](docs/i18n/README.fr.md) · [Русский](docs/i18n/README.ru.md) · [Tiếng Việt](docs/i18n/README.vi.md) · [Türkçe](docs/i18n/README.tr.md)

</div>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/readme-chat-dark.png">
  <img src="docs/images/readme-chat-light.png" alt="Chat view with a tool diff and agents across several hosts">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/readme-explorer-dark.png">
  <img src="docs/images/readme-explorer-light.png" alt="Chat view with Explorer and an attached file in the composer">
</picture>

<details>
<summary>Inline approvals and the multi-host inbox</summary>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/readme-approval-dark.png">
  <img src="docs/images/readme-approval-light.png" alt="Chat paused at an inline approval card with numbered choices">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/readme-hosts-dark.png">
  <img src="docs/images/readme-hosts-light.png" alt="Main window with several hosts, units and human decisions">
</picture>

</details>

## What it does

- **Keep agents running.** Manage sessions (units) in tmux on macOS and Linux, locally or over ssh. Each host runs a local Airship service; no relay or Airship account is required.
- **Work in native chat.** Read conversations, inspect tool diffs and answer approvals inline. The terminal is one click away. Explore local files and drag them into chat; remote uploads go through the CLI.
- **See what needs you.** One inbox for human decisions, permission dialogs and failures. Agents recommend; humans answer; answers arrive verbatim.
- **Spread work across machines.** Place units by capacity, use Git worktrees and move workspaces, sessions and decisions between hosts with preflight checks, destination verification and rollback when safe.
- **Keep context and workflow under control.** Refresh Claude with a saved handoff; compact Codex at a configured threshold. Use the shipped framework or bring your own.
- **Stay on the keyboard.** Menus, tooltips and the command palette surface shortcuts throughout the Mac app. Press ⌘/ for the searchable reference.

## Install

### CLI

Each host needs a native Airship release and **tmux 3.2+**, plus an installed, authenticated Claude Code and/or Codex CLI. Remote hosts need noninteractive ssh key authentication; connection settings stay in your ssh config. A local-only setup needs no ssh. Git is required for worktrees and Git workspace moves; the default framework's GitHub lanes also need authenticated `gh`. The CLI is built from the root Rust workspace and needs no Python interpreter.

```sh
curl -fsSL https://airship.party/install.sh | sh
export PATH="$HOME/.airship/bin:$PATH"
```

The installer verifies `SHA256SUMS`, installs the matching native executable, then initializes Airship, including the periodic tick and tmux service. Add the PATH line to your shell startup file; the installer does not edit it.

To inspect setup first:

```sh
curl -fsSL https://airship.party/install.sh | sh -s -- --no-init
airship init --dry-run
airship init
```

Use `init --no-scheduler` to manage ticks yourself; later `init` preserves that choice, and `init --scheduler` opts back in. Setup records integrations in `~/.airship/install.json`. `uninstall --keep-data` removes recorded, unedited integrations and refuses to remove running units without an explicit request. See [setup and uninstall](docs/cli.md#uninstall).

For offline release files, put the platform executable and `SHA256SUMS` together and use `install.sh --from` with that directory, or supply an HTTPS release base URL. From source:

```sh
make release-artifacts PLATFORM=macos-arm64
sh dist/install.sh --from dist
```

Build the CLI directly with `cargo build --release -p airship`; the executable is `target/release/airship`. Native release platforms are `macos-arm64`, `macos-x86_64`, `macos-universal`, `linux-x86_64` and `linux-aarch64`.

### Mac app

Requires **macOS 15+**. Download `Airship-<version>.dmg` from [GitHub Releases](https://github.com/lorenjphillips/airship/releases/latest), drag Airship to Applications, open the installed copy and choose **Install and set up**. It bundles the matching CLI, checks the native CLI and tmux, and explains missing dependencies. Choose System, Light or Dark in Settings → Appearance.

For Homebrew, download the release cask and install the local file:

```sh
curl -fsSL https://github.com/lorenjphillips/airship/releases/latest/download/airship.rb -o airship.rb
brew install --cask ./airship.rb
```

See [local cask usage](https://github.com/Homebrew/homebrew-cask/blob/main/USAGE.md). The DMG and cask require a published signed release; unsigned artifacts are for development. Packaged source builds require Swift 6.2+ and macOS SDK 26+; full Xcode is needed for app tests and universal releases:

```sh
make release-artifacts PLATFORM=macos-universal
cargo xtask release stage macos-universal dist dist/app-cli
app_dest=$(mktemp -d)
AIRSHIP_APP_DEST="$app_dest" AIRSHIP_CLI_DIST="$PWD/dist/app-cli" app/build.sh --no-open
open "$app_dest/Airship.app"
```

Source builds are ad-hoc signed by default. See the [app guide](app/AGENTS.md) and [synthetic preview harness](app/Preview/README.md). All screenshots above use synthetic data.

### Always-on hosts

`airship doctor` and `airship host check` check system sleep, restart after power loss, wake for network access, FileVault and automatic login. For a dedicated Mac host, `sudo pmset -a sleep 0 autorestart 1 womp 1` configures the power settings; a user must also log in after each restart for Airship's services to run. FileVault requires an unlock and prevents automatic login. These checks only advise; laptops receive info instead of warnings.

## Five-minute quickstart

Try the workflow without credentials or an agent CLI; the tour creates temporary units and files, demonstrates decisions and verbatim delivery, then cleans up:

```sh
airship tour --runtime stub
```

For real work, authenticate your runtime and run from a repository:

```sh
airship start helper --runtime claude --cwd "$PWD" --prompt "Explain this repository"
airship status
airship attach helper
# Detach with Ctrl-b, then d; the agent keeps running.
airship send helper --text "List the next three useful improvements" --queue
```

Use `--runtime codex` for Codex. Add a machine through an existing ssh alias (replace `worker-ssh`):

```sh
airship host add box-a --ssh worker-ssh
airship doctor --mesh
airship start remote-helper --runtime codex --host box-a --cwd /path/to/repo
airship status --host all
```

`host add` deploys Airship; runtime installation and login remain yours. Move with `airship move check helper --to box-a`, then `airship move helper --to box-a`. `airship evacuate box-a --dry-run` previews evacuation, excluding orchestrators unless requested. See [moves and recovery](docs/cli.md#move).

## Permissions

Every host defaults to **Asks first** (`ask`). Claude uses `acceptEdits`; ordinary edits may proceed while commands outside allowed permissions ask. Codex uses a workspace-write sandbox and on-request approvals. Dialogs pause work and appear as needing you; noninteractive lanes report denied actions instead of waiting at a prompt.

**Full Access** removes runtime approvals and the runtime sandbox. Tools have your user's access, including credentials and network services. This is a per-host choice; the human-answer guard is not a security sandbox. Inspect before enabling:

```sh
airship host set box-a --permissions unattended --dry-run
airship host set box-a --unattended on --confirm "unattended box-a" --apply idle
# Return to asks-first; affected units restart when next ready.
airship host set box-a --unattended off --apply idle
airship host permissions
```

Changes take effect on restart: `--apply idle` waits for the next ready point on the same conversation; `--apply now` interrupts the turn. Without `--apply`, loosening waits for the next restart. Check the unit's badge until it restarts. In-place adopted sessions are skipped; unreachable hosts retain their last policy and show as stale. Moves use the destination's policy. **Auto-review** (`auto`) uses runtime approval review where supported, falling back to `ask`. The app's host Permissions sheet shows the same controls and impact. See [permission modes](docs/cli.md#host-permissions).

## Frameworks

The shipped `default` framework supplies orchestration briefs, build/review/resolve/gate lanes, tiers, runners, refresh text and tick checks. Inspect it with `airship role ls` and `airship framework describe`. An orchestrator coordinates work; a lane runs a bounded task; an agent is a general session. Orchestrators have refresh enabled; lanes cannot ask decisions. Tick handles health, delivery, restarts and framework checks; `tick --fast` runs frequent checks.

Extend blocks with `framework new`, flatten a standalone copy with `framework eject`, or select a directory with `framework use`. `airship framework use none` retains sessions, decisions, refresh and moves. Run plain command lanes with `airship lane run checks -- make test`. See the [framework example](docs/framework-example.md).

## Drive it from agents and scripts

`airship guide` tailors instructions to the caller and setup. `airship commands --json` exposes commands, flags, schemas and `agent_safe` metadata. Use the ready gate rather than typing into tmux:

```sh
airship start worker --runtime codex --worktree --json
airship wait worker --until ready --timeout 60 --json
airship send worker --text "Review the tests" --queue --json
# Adopt an existing pane listed in status.
airship adopt default:%7 --as existing --in-place --json
# Outside agents request a human answer and poll for it.
airship ask --as nightly --question "Run the extended checks?" --rec "Run them" --json
airship decisions get "$decision_id" --wait 60 --json
```

Set `decision_id` to the returned id. Agents must never answer decisions or invent operator messages. Humans answer in the app or from an external shell with `airship answer <decision-id> --accept --operator`.

JSON uses an `airship/v1` envelope: `ok`, `data`, `warnings`, and an `error` with `kind`, `code`, `message`, `hint` on failure. Streams emit events before the final envelope; status watch runs until stopped. Commands never prompt except `attach`. Exit 0 means success; 1–4 cover internal/usage/capacity/not-found errors, 5–9 readiness/refusal/reachability/partial/ambiguity, 10–13 move recovery or progress, and 14 framework errors. Handle `error.code` and hints; never blindly retry writes. See the [wire protocol](docs/protocol.md) and [CLI reference](docs/cli.md).

## Models and context

Each runtime chooses its model by default. Discover ids from the installed CLIs:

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

Replace `<model>` with your choice. Use `--host box-a` for host defaults, or `start --model` / `--effort` / `--ctx-limit` for one unit. `models ctx` controls the refresh/compaction threshold, not the maximum window. If discovery cannot find a window, set `models.<runtime>.windows` to a JSON map of ids to token counts. Defaults affect future launches; `airship set` changes an existing unit. See [model and context resolution](docs/cli.md#models-ls).

## iOS companion (preview)

A native companion is available in source under `ios/`: sessions, recent output, messages and individual decision answers, with an offline demo. It connects through the optional [mobile bridge](docs/mobile.md) and a private HTTPS proxy, such as Tailscale Serve. The [iOS guide](docs/mobile-ios.md) covers connection setup, iPhone Duo layouts and checks. This development preview needs device and private HTTPS validation before distribution.

## Docs and contributing

- [CLI reference](docs/cli.md) · [JSON protocol](docs/protocol.md)
- [Framework example](docs/framework-example.md) · [Mac app](app/AGENTS.md)
- [Contributing](CONTRIBUTING.md) · [agent instructions](AGENTS.md) · [translations](docs/i18n/CONTRIBUTING.md)
- [Releasing](docs/releasing.md) · [private vulnerability reports](SECURITY.md)

Run `make check` for local validation. Tests use synthetic runtimes, disposable homes and private sockets; they never touch live services.

## License

[MIT](LICENSE). See [third-party notices](THIRD_PARTY_NOTICES.md) for terminal dependency licenses.
