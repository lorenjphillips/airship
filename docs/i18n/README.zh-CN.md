<!-- Translated from README.md; source-blob: cddcd73091015bb3be4bf84184792da26ced79ad -->
<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../brand/lockup-dark.svg">
  <img src="../../brand/lockup.svg" alt="airship" width="280">
</picture>

通过一个 CLI 和原生 Mac 应用，在你自己的多台机器上运行 Claude Code 和 Codex 智能体。

[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](../../LICENSE)
[![Platforms: macOS and Linux](https://img.shields.io/badge/platform-macOS%20%7C%20Linux-lightgrey)](#安装)
[![Rust 1.99](https://img.shields.io/badge/rust-1.99-orange?logo=rust)](../../rust-toolchain.toml)
[![Swift 6](https://img.shields.io/badge/swift-6-F05138?logo=swift&logoColor=white)](../../app/AGENTS.md)
[![Runtimes: Claude Code and Codex](https://img.shields.io/badge/runtimes-Claude%20Code%20%7C%20Codex-D97757)](#五分钟上手)
[![PRs welcome](https://img.shields.io/badge/PRs-welcome-brightgreen)](../../CONTRIBUTING.md)

[English](../../README.md) · **[简体中文](README.zh-CN.md)** · [繁體中文](README.zh-TW.md) · [日本語](README.ja.md) · [한국어](README.ko.md) · [Español](README.es.md) · [Português](README.pt-BR.md) · [Deutsch](README.de.md) · [Français](README.fr.md) · [Русский](README.ru.md) · [Tiếng Việt](README.vi.md) · [Türkçe](README.tr.md)

</div>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-chat-dark.png">
  <img src="../../docs/images/readme-chat-light.png" alt="聊天视图，显示工具差异和分布在多台主机上的智能体">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-explorer-dark.png">
  <img src="../../docs/images/readme-explorer-light.png" alt="聊天视图，旁边是 Explorer，输入框中包含文件引用">
</picture>

<details>
<summary>内联审批与集群收件箱</summary>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-approval-dark.png">
  <img src="../../docs/images/readme-approval-light.png" alt="聊天在内联审批卡片处暂停，卡片提供编号选项">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-hosts-dark.png">
  <img src="../../docs/images/readme-hosts-light.png" alt="主窗口显示多台主机、多个单元和等待人工决定的问题">
</picture>

</details>

## 功能

- **让智能体持续运行。** 在 macOS 和 Linux 的 tmux 中管理会话（单元），支持本地和 ssh 远程连接。无需中继、Airship 账号或 Airship 守护进程。
- **在原生聊天界面工作。** 阅读对话、查看工具差异并直接处理审批。点一下即可切换到终端。浏览本地文件并拖入聊天；远程上传通过 CLI 完成。
- **集中处理需要你的事项。** 人工决定、权限对话框和故障汇聚到同一收件箱。智能体给出建议，由人作答，答案原样传递。
- **将工作分配到多台机器。** 按容量放置单元，使用 Git worktree，并在主机间迁移工作区、会话和人工决定；迁移前检查，迁移后验证，安全时可回滚。
- **掌控上下文和工作流。** Claude 保存交接内容后刷新上下文；Codex 按配置阈值压缩上下文。可使用内置框架，也可自定义。
- **用键盘高效操作。** Mac 应用的菜单、工具提示和命令面板随处展示快捷键。按 ⌘/ 打开可搜索的快捷键参考。

## 安装

### CLI

Each host needs a native Airship release and **tmux 3.2+**, plus an installed, authenticated Claude Code and/or Codex CLI. Remote hosts need noninteractive ssh key authentication; connection settings stay in your ssh config. A local-only setup needs no ssh. Git is required for worktrees and Git workspace moves; the default framework's GitHub lanes also need authenticated `gh`. The CLI is built from the root Rust workspace and needs no Python interpreter.

```sh
curl -fsSL https://airship.party/install.sh | sh
export PATH="$HOME/.airship/bin:$PATH"
```

The installer verifies `SHA256SUMS`, installs the matching native executable, then initializes Airship, including the periodic tick and tmux service. Add the PATH line to your shell startup file; the installer does not edit it.

如需先检查安装计划：

```sh
curl -fsSL https://airship.party/install.sh | sh -s -- --no-init
airship init --dry-run
airship init
```

使用 `init --no-scheduler` 可自行管理 tick；之后的 `init` 会保留此选择，`init --scheduler` 可重新启用调度。安装过程将集成记录在 `~/.airship/install.json`。`uninstall --keep-data` 仅移除已记录且未被修改的集成，未经明确要求不会移除正在运行的单元。参见[安装与卸载](../../docs/spec/config.md#8-files-outside-airship_home-and-uninstall)。

For offline release files, put the platform executable and `SHA256SUMS` together and use `install.sh --from` with that directory, or supply an HTTPS release base URL. From source:

```sh
make release-artifacts PLATFORM=macos-arm64
sh dist/install.sh --from dist
```

Build the CLI directly with `cargo build --release -p airship`; the executable is `target/release/airship`. Native release platforms are `macos-arm64`, `macos-x86_64`, `macos-universal`, `linux-x86_64` and `linux-aarch64`.

### Mac 应用

需要 **macOS 15+**。从 [GitHub Releases](https://github.com/lorenjphillips/airship/releases/latest) 下载 `Airship-<version>.dmg`，将 Airship 拖入 Applications，打开已安装的副本并选择 **Install and set up**。应用内附匹配版本的 CLI，会检查 Airship CLI 和 tmux，并说明缺少哪些依赖。可在 Settings → Appearance 中选择 System、Light 或 Dark。

使用 Homebrew 时，下载发布版 cask 并安装本地文件：

```sh
curl -fsSL https://github.com/lorenjphillips/airship/releases/latest/download/airship.rb -o airship.rb
brew install --cask ./airship.rb
```

参见[本地 cask 用法](https://github.com/Homebrew/homebrew-cask/blob/main/USAGE.md)。DMG 和 cask 需等待已签名版本发布；未签名的 CI 产物仅用于开发。从源码构建需要 Swift 6 和 macOS SDK；应用测试和通用架构发布需要完整 Xcode：

```sh
make release-artifacts PLATFORM=macos-universal
app_dest=$(mktemp -d)
AIRSHIP_APP_DEST="$app_dest" app/build.sh --no-open
open "$app_dest/Airship.app"
```

源码构建默认使用 ad-hoc 签名。参见[应用指南](../../app/AGENTS.md)、[设计系统](../../docs/design/system.md)和[合成预览工具](../../app/Preview/README.md)。以上截图均使用合成数据。

## 五分钟上手

无需凭据或智能体 CLI 即可体验工作流；演示会创建临时单元和文件，展示人工决定与原样传递答案，然后清理：

```sh
airship tour --runtime stub
```

实际工作前，先完成运行时认证，再从仓库目录执行：

```sh
airship start helper --runtime claude --cwd "$PWD" --prompt "Explain this repository"
airship status
airship attach helper
# Detach with Ctrl-b, then d; the agent keeps running.
airship send helper --text "List the next three useful improvements" --queue
```

使用 `--runtime codex` 可选择 Codex。通过已有 ssh 别名添加机器（替换 `worker-ssh`）：

```sh
airship host add box-a --ssh worker-ssh
airship doctor --mesh
airship start remote-helper --runtime codex --host box-a --cwd /path/to/repo
airship status --host all
```

`host add` 部署 Airship；运行时的安装和登录仍由你完成。先执行 `airship move check helper --to box-a` 检查，再用 `airship move helper --to box-a` 迁移。`airship evacuate box-a --dry-run` 可预览疏散，默认排除编排器，除非明确要求包含。参见[迁移与恢复](../../docs/spec/moves.md)。

## 权限

每台主机默认采用 **Asks first（先询问）**（`ask`）。Claude 使用 `acceptEdits`：普通编辑可直接执行，超出许可范围的命令会询问。Codex 使用 workspace-write 沙箱和按需审批。对话框会暂停工作并标记为需要你处理；非交互式任务通道会在结果中报告被拒绝的操作，不会等待提示输入。

**Full Access（无人值守）** 取消运行时审批和沙箱。工具拥有当前用户的访问权限，包括凭据和网络服务。这是逐主机的选择；限制人工问题只能由人回答的机制并非安全沙箱。启用前先检查：

```sh
airship host set box-a --permissions unattended --dry-run
airship host set box-a --unattended on --confirm "unattended box-a" --apply idle
# Return to asks-first; affected units restart when next ready.
airship host set box-a --unattended off --apply idle
airship host permissions
```

更改在重启后生效：`--apply idle` 等待同一对话的下一个就绪点；`--apply now` 会中断当前轮次。不指定 `--apply` 时，放宽权限要等到下次重启。重启前请查看单元的权限标记。原地接管的会话会跳过；无法连接的主机保留上次策略并标为过期。迁移使用目标主机策略。**Auto-review（自动审核）**（`auto`）在支持时使用运行时审批审核，否则回退到 `ask`。应用中的主机 Permissions 面板提供相同控制并展示影响。参见[权限模式](../../docs/spec/config.md#6-permission-modes-and-full-access)。

## 框架

内置 `default` 框架提供编排简报、build/review/resolve/gate 任务通道、层级、执行器、刷新文本和 tick 检查。可用 `airship role ls` 和 `airship framework describe` 查看。编排器协调工作；任务通道执行范围明确的任务；智能体是通用会话。编排器启用上下文刷新；任务通道不能发起人工决定请求。tick 负责健康检查、消息传递、重启和框架检查；`tick --fast` 执行频繁检查。

使用 `framework new` 扩展模块，`framework eject` 导出独立完整副本，或用 `framework use` 选择目录。`airship framework use none` 保留会话、人工决定、刷新和迁移功能。普通命令任务通道可用 `airship lane run checks -- make test` 运行。参见[框架示例](../../docs/framework-example.md)。

## 从智能体和脚本调用

`airship guide` 根据调用方和当前配置提供说明。`airship commands --json` 列出命令、标志、模式和 `agent_safe` 元数据。请使用就绪检查，不要直接向 tmux 输入：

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

将 `decision_id` 设为返回的 id。智能体绝不能回答人工决定或伪造操作员消息。人可以在应用中作答，也可以在外部 shell 执行 `airship answer <decision-id> --accept --operator`。

JSON 使用 `airship/v1` 响应封装：包含 `ok`、`data`、`warnings`，失败时包含带 `kind`、`code`、`message`、`hint` 的 `error`。流式命令先输出事件，再输出最终响应封装；状态监视持续运行，直到被停止。除 `attach` 外，命令都不会交互式询问。退出码 0 表示成功；1–4 对应内部、用法、容量和未找到错误，5–9 对应未就绪、拒绝、不可达、部分结果和歧义，10–13 对应迁移恢复或进行中，14 对应框架错误。请处理 `error.code` 和提示，切勿盲目重试写操作。参见[通信协议](../../docs/protocol.md)和 [CLI 参考](../../docs/cli.md)。

## 模型与上下文

默认由各运行时选择模型。从已安装的 CLI 查询可用 id：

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

将 `<model>` 替换为所选模型。用 `--host box-a` 设置主机默认值，或用 `start --model` / `--effort` / `--ctx-limit` 设置单个单元。`models ctx` 控制刷新或压缩阈值，而非最大上下文窗口。若无法发现窗口大小，将 `models.<runtime>.windows` 设为模型 id 到 token 数的 JSON 映射。默认值影响后续启动；用 `airship set` 修改已有单元。参见[模型与上下文解析](../../docs/spec/config.md#7-models-and-context)。

## 文档与贡献

- [CLI 参考](../../docs/cli.md) · [JSON 协议](../../docs/protocol.md)
- [架构](../../docs/spec/00-architecture.md) · [配置](../../docs/spec/config.md) · [运行时](../../docs/spec/runtimes.md)
- [框架示例](../../docs/framework-example.md) · [迁移](../../docs/spec/moves.md) · [Mac 应用](../../docs/spec/app.md) · [测试](../../docs/spec/testing.md)
- [贡献指南](../../CONTRIBUTING.md) · [智能体指引](../../AGENTS.md) · [翻译](../../docs/i18n/CONTRIBUTING.md)
- [发布](../../docs/releasing.md) · [私密漏洞报告](../../SECURITY.md)

Run `make test`, `make lint-boundary`, `make scrub`, `make e2e` and `make release-artifacts`; app changes also need `swift build` and `swift test` from `app/`. Tests isolate homes, runtimes and tmux sockets. Native containment and acceptance checks live in `xtask/`; executable tests require isolated fixture homes and inherited containment.

## 许可证

[MIT](../../LICENSE)。终端依赖的许可证见[第三方声明](../../THIRD_PARTY_NOTICES.md)。由 Marker 构建。
