<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="brand/lockup-dark.svg">
  <img src="brand/lockup.svg" alt="airship" width="280">
</picture>

Run Claude Code and Codex agents across your machines from one CLI and a native Mac app.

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

- **Keep agents running.** Manage sessions (units) in tmux on macOS and Linux, locally or over SSH. Each host runs its own Airship service without a relay or Airship account.
- **Work in native chat.** Read conversations, inspect tool diffs and answer approvals inline. Open the terminal in one click, browse local files and drag them into chat. Use the CLI for remote uploads.
- **See what needs you.** One inbox shows decisions, permission dialogs and failures. Agents recommend actions and receive human answers verbatim.
- **Spread work across machines.** Place units by capacity and use Git worktrees. Move workspaces, sessions and decisions between hosts with preflight checks, destination verification and rollback when safe.
- **Manage context and workflows.** Refresh Claude with a saved handoff and compact Codex at a configured threshold. Use the default framework or bring your own.
- **Find keyboard shortcuts.** See shortcuts in menus, tooltips and the Mac app's command palette. Press ⌘/ to search the reference.

## Install

### CLI

Each host needs a native Airship release, **tmux 3.2+** and an authenticated Claude Code or Codex CLI. Remote hosts use your SSH config and require noninteractive key authentication. Worktrees and Git workspace moves require Git. The default framework's GitHub lanes also need authenticated `gh`. The CLI builds from the root Rust workspace and runs without Python.

```sh
curl -fsSL https://airship.party/install.sh | sh
export PATH="$HOME/.airship/bin:$PATH"
```

The installer verifies `SHA256SUMS`, installs the matching native executable and sets up Airship, including scheduled ticks and the tmux service. Add the PATH line to your shell startup file yourself.

Preview setup before initializing.

```sh
curl -fsSL https://airship.party/install.sh | sh -s -- --no-init
airship init --dry-run
airship init
```

Use `init --no-scheduler` to manage ticks yourself. Later `init` runs keep that choice until you use `init --scheduler`. Setup records integrations in `~/.airship/install.json`. `uninstall --keep-data` removes recorded, unedited integrations and requires explicit permission to stop running units. See [setup and uninstall](docs/cli.md#uninstall).

Pass a directory containing the platform executable and `SHA256SUMS` or an HTTPS release base URL to `install.sh --from`. To install from source, build release artifacts first.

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

See [local cask usage](https://github.com/Homebrew/homebrew-cask/blob/main/USAGE.md). The DMG and cask require a published signed release. Use unsigned artifacts for development. Packaged source builds require Swift 6.2+ and macOS SDK 26+. App tests and universal releases require full Xcode.

```sh
make release-artifacts PLATFORM=macos-universal
cargo xtask release stage macos-universal dist dist/app-cli
app_dest=$(mktemp -d)
AIRSHIP_APP_DEST="$app_dest" AIRSHIP_CLI_DIST="$PWD/dist/app-cli" app/build.sh --no-open
open "$app_dest/Airship.app"
```

Source builds are ad-hoc signed by default. See the [app guide](app/AGENTS.md) and [synthetic preview harness](app/Preview/README.md). All screenshots above use synthetic data.

### Always-on hosts

`airship doctor` and `airship host check` inspect system sleep, restart after power loss, wake for network access, FileVault and automatic login. For a dedicated Mac host, configure power settings with `sudo pmset -a sleep 0 autorestart 1 womp 1`. Airship's services need a user login after each restart. FileVault requires an unlock and prevents automatic login. These checks are advisory and report laptop findings as informational.

## Five-minute quickstart

The tour shows decisions and verbatim answers without credentials or an agent CLI. It cleans up its temporary units and files.

```sh
airship tour --runtime stub
```

To start an agent, authenticate your runtime and run these commands from a repository.

```sh
airship start helper --runtime claude --cwd "$PWD" --prompt "Explain this repository"
airship status
airship attach helper
# Detach with Ctrl-b, then d; the agent keeps running.
airship send helper --text "List the next three useful improvements" --queue
```

Use `--runtime codex` for Codex. To add a machine, replace `worker-ssh` with an existing SSH alias.

```sh
airship host add box-a --ssh worker-ssh
airship doctor --mesh
airship start remote-helper --runtime codex --host box-a --cwd /path/to/repo
airship status --host all
```

`host add` deploys Airship. Install and authenticate the runtime on the remote host. Check the move with `airship move check helper --to box-a`, then run `airship move helper --to box-a`. `airship evacuate box-a --dry-run` previews evacuation and skips orchestrators by default. See [moves and recovery](docs/cli.md#move).

## Permissions

Every host defaults to **Asks first** (`ask`). Claude uses `acceptEdits`, which allows ordinary edits and prompts for commands outside allowed permissions. Codex uses a workspace-write sandbox and on-request approvals. Dialogs pause work and appear as needing you. Noninteractive lanes report denied actions without waiting at a prompt.

**Full Access** disables runtime approvals and sandboxing for the host. Tools have your user's access, including credentials and network services. The human-answer guard provides no sandboxing. Preview the change before enabling it.

```sh
airship host set box-a --permissions unattended --dry-run
airship host set box-a --unattended on --confirm "unattended box-a" --apply idle
# Return to asks-first; affected units restart when next ready.
airship host set box-a --unattended off --apply idle
airship host permissions
```

Changes take effect on restart. `--apply idle` waits for the next ready point in the same conversation. `--apply now` interrupts the turn. Without `--apply`, looser permissions wait for the next restart. Check the unit's badge until it restarts. Airship skips in-place adoptions. Unreachable hosts keep their last policy and appear stale. Moves use the destination's policy. **Auto-review** (`auto`) uses runtime approval review where supported and falls back to `ask`. The app's host Permissions sheet shows the same controls and impact. See [permission modes](docs/cli.md#host-permissions).

## Frameworks

The `default` framework includes orchestration briefs, build/review/resolve/gate lanes, tiers, runners, refresh text and tick checks. Inspect it with `airship role ls` and `airship framework describe`. Orchestrators coordinate work and have refresh enabled. Lanes run bounded tasks and cannot ask for decisions. Agents are general sessions. Tick handles health, delivery, restarts and framework checks. Use `tick --fast` for frequent checks.

Extend blocks with `framework new`, flatten a standalone copy with `framework eject`, or select a directory with `framework use`. `airship framework use none` retains sessions, decisions, refresh and moves. Run plain command lanes with `airship lane run checks -- make test`. See the [framework example](docs/framework-example.md).

## Drive it from agents and scripts

`airship guide` tailors instructions to the caller and setup. `airship commands --json` lists commands, flags, schemas and `agent_safe` metadata. Send input through the ready gate.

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

Set `decision_id` from the `airship ask` response. Agents must never answer decisions or invent operator messages. Humans answer in the app or run `airship answer <decision-id> --accept --operator` from an external shell.

JSON responses use an `airship/v1` envelope with `ok`, `data`, `warnings` and, on failure, an `error` with `kind`, `code`, `message` and `hint`. Streams emit events before the final envelope. Status watch runs until stopped. Only `attach` is interactive. Exit 0 means success. Codes 1–4 cover internal/usage/capacity/not-found errors, 5–9 readiness/refusal/reachability/partial/ambiguity, 10–13 move recovery or progress, and 14 framework errors. Check `error.code` and hints before retrying writes. See the [wire protocol](docs/protocol.md) and [CLI reference](docs/cli.md).

## Models and context

Each runtime chooses its model by default. List model IDs for installed runtimes before choosing defaults.

```sh
airship models ls
airship models defaults
airship runtimes update --host all
airship models use claude '<model>' --role orchestrator
airship models use codex '<model>' --role lane
airship models ctx claude 70%
airship models ctx codex auto
# Only if discovery cannot determine your chosen model's window:
airship config set models.claude.windows '{"<model>": 200000}'
```

Replace `<model>` with your choice. Use `--host box-a` for host defaults. For one unit, pass `--model`, `--effort` or `--ctx-limit` to `start`. `models ctx` sets the refresh or compaction threshold. If discovery cannot find a model's maximum context window, set `models.<runtime>.windows` to a JSON map of model IDs to token counts. Defaults affect future launches. Use `airship set` to change an existing unit. See [model and context resolution](docs/cli.md#models-ls).

## iOS companion (preview)

The native companion in `ios/` shows sessions and recent output, lets you send messages and answer individual decisions, and has an offline demo. It connects through the optional [mobile bridge](docs/mobile.md) and a private HTTPS proxy such as Tailscale Serve. The [iOS guide](docs/mobile-ios.md) covers setup, iPhone Duo layouts and checks. The preview needs device and private HTTPS validation before distribution.

## Docs and contributing

- [CLI reference](docs/cli.md) · [JSON protocol](docs/protocol.md)
- [Framework example](docs/framework-example.md) · [Mac app](app/AGENTS.md)
- [Contributing](CONTRIBUTING.md) · [agent instructions](AGENTS.md) · [translations](docs/i18n/CONTRIBUTING.md)
- [Releasing](docs/releasing.md) · [private vulnerability reports](SECURITY.md)

Run `make check` for local validation. Tests use synthetic runtimes, disposable homes and private sockets; they never touch live services.

## License

[MIT](LICENSE). See [third-party notices](THIRD_PARTY_NOTICES.md) for terminal dependency licenses.
