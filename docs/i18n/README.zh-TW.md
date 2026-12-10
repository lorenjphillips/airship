<!-- Translated from README.md; source-blob: cddcd73091015bb3be4bf84184792da26ced79ad -->
<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../brand/lockup-dark.svg">
  <img src="../../brand/lockup.svg" alt="airship" width="280">
</picture>

透過一個 CLI 和原生 Mac 應用程式，在你自己的多台機器上執行 Claude Code 和 Codex 代理程式。

[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](../../LICENSE)
[![Platforms: macOS and Linux](https://img.shields.io/badge/platform-macOS%20%7C%20Linux-lightgrey)](#安裝)
[![Rust 1.99](https://img.shields.io/badge/rust-1.99-orange?logo=rust)](../../rust-toolchain.toml)
[![Swift 6](https://img.shields.io/badge/swift-6-F05138?logo=swift&logoColor=white)](../../app/AGENTS.md)
[![Runtimes: Claude Code and Codex](https://img.shields.io/badge/runtimes-Claude%20Code%20%7C%20Codex-D97757)](#五分鐘上手)
[![PRs welcome](https://img.shields.io/badge/PRs-welcome-brightgreen)](../../CONTRIBUTING.md)

[English](../../README.md) · [简体中文](README.zh-CN.md) · **[繁體中文](README.zh-TW.md)** · [日本語](README.ja.md) · [한국어](README.ko.md) · [Español](README.es.md) · [Português](README.pt-BR.md) · [Deutsch](README.de.md) · [Français](README.fr.md) · [Русский](README.ru.md) · [Tiếng Việt](README.vi.md) · [Türkçe](README.tr.md)

</div>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-chat-dark.png">
  <img src="../../docs/images/readme-chat-light.png" alt="聊天視圖，顯示工具差異和分布在多台主機上的代理程式">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-explorer-dark.png">
  <img src="../../docs/images/readme-explorer-light.png" alt="聊天視圖，旁邊是 Explorer，輸入框中包含檔案引用">
</picture>

<details>
<summary>行內核准與叢集收件箱</summary>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-approval-dark.png">
  <img src="../../docs/images/readme-approval-light.png" alt="聊天在行內核准卡片處暫停，卡片提供編號選項">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-hosts-dark.png">
  <img src="../../docs/images/readme-hosts-light.png" alt="主視窗顯示多台主機、多個單元和等待人工決定的問題">
</picture>

</details>

## 功能

- **讓代理程式持續執行。** 在 macOS 和 Linux 的 tmux 中管理工作階段（單元），支援本機和 ssh 遠端連接。無需中繼、Airship 帳號或 Airship 背景常駐程序。
- **在原生聊天介面工作。** 閱讀對話、檢視工具差異並直接處理核准。點一下即可切換到終端機。瀏覽本機檔案並拖入聊天；遠端上傳透過 CLI 完成。
- **集中處理需要你的事項。** 人工決定、權限對話框和故障匯聚到同一收件箱。代理程式給出建議，由人作答，答案原文傳遞。
- **將工作分配到多台機器。** 按容量放置單元，使用 Git worktree，並在主機間移轉工作區、工作階段和人工決定；移轉前檢查，移轉後驗證，安全時可復原。
- **掌控上下文和工作流程。** Claude 保存交接內容後更新上下文；Codex 按組態門檻壓縮上下文。可使用內建框架，也可自訂。
- **用鍵盤高效操作。** Mac 應用程式的選單、工具提示和指令面板隨處展示快速鍵。按 ⌘/ 開啟可搜尋的快速鍵參考。

## 安裝

### CLI

Each host needs a native Airship release and **tmux 3.2+**, plus an installed, authenticated Claude Code and/or Codex CLI. Remote hosts need noninteractive ssh key authentication; connection settings stay in your ssh config. A local-only setup needs no ssh. Git is required for worktrees and Git workspace moves; the default framework's GitHub lanes also need authenticated `gh`. The CLI is built from the root Rust workspace and needs no Python interpreter.

```sh
curl -fsSL https://airship.party/install.sh | sh
export PATH="$HOME/.airship/bin:$PATH"
```

The installer verifies `SHA256SUMS`, installs the matching native executable, then initializes Airship, including the periodic tick and tmux service. Add the PATH line to your shell startup file; the installer does not edit it.

如需先檢查安裝計畫：

```sh
curl -fsSL https://airship.party/install.sh | sh -s -- --no-init
airship init --dry-run
airship init
```

使用 `init --no-scheduler` 可自行管理 tick；之後的 `init` 會保留此選擇，`init --scheduler` 可重新啟用排程。安裝過程將整合記錄在 `~/.airship/install.json`。`uninstall --keep-data` 僅移除已記錄且未被修改的整合，未經明確要求不會移除正在執行的單元。參見[安裝與解除安裝](../../docs/spec/config.md#8-files-outside-airship_home-and-uninstall)。

For offline release files, put the platform executable and `SHA256SUMS` together and use `install.sh --from` with that directory, or supply an HTTPS release base URL. From source:

```sh
make release-artifacts PLATFORM=macos-arm64
sh dist/install.sh --from dist
```

Build the CLI directly with `cargo build --release -p airship`; the executable is `target/release/airship`. Native release platforms are `macos-arm64`, `macos-x86_64`, `macos-universal`, `linux-x86_64` and `linux-aarch64`.

### Mac 應用程式

需要 **macOS 15+**。從 [GitHub Releases](https://github.com/lorenjphillips/airship/releases/latest) 下載 `Airship-<version>.dmg`，將 Airship 拖入 Applications，開啟已安裝的副本並選擇 **Install and set up**。應用程式內附匹配版本的 CLI，會檢查 Airship CLI 和 tmux，並說明缺少哪些相依套件。可在 Settings → Appearance 中選擇 System、Light 或 Dark。

使用 Homebrew 時，下載發布版 cask 並安裝本機檔案：

```sh
curl -fsSL https://github.com/lorenjphillips/airship/releases/latest/download/airship.rb -o airship.rb
brew install --cask ./airship.rb
```

參見[本機 cask 使用方式](https://github.com/Homebrew/homebrew-cask/blob/main/USAGE.md)。DMG 和 cask 需等待已簽章版本發布；未簽章的 CI 產出僅用於開發。從原始碼建置需要 Swift 6 和 macOS SDK；應用程式測試和通用架構發布需要完整 Xcode：

```sh
make release-artifacts PLATFORM=macos-universal
app_dest=$(mktemp -d)
AIRSHIP_APP_DEST="$app_dest" app/build.sh --no-open
open "$app_dest/Airship.app"
```

原始碼建置預設使用 ad-hoc 簽章。參見[應用程式指南](../../app/AGENTS.md)、[設計系統](../../docs/design/system.md)和[合成預覽工具](../../app/Preview/README.md)。以上截圖均使用合成資料。

## 五分鐘上手

無需憑證或代理程式 CLI 即可體驗工作流程；示範會建立暫存單元和檔案，展示人工決定與原文傳遞答案，然後清理：

```sh
airship tour --runtime stub
```

實際工作前，先完成執行環境驗證，再從儲存庫目錄執行：

```sh
airship start helper --runtime claude --cwd "$PWD" --prompt "Explain this repository"
airship status
airship attach helper
# Detach with Ctrl-b, then d; the agent keeps running.
airship send helper --text "List the next three useful improvements" --queue
```

使用 `--runtime codex` 可選擇 Codex。透過已有 ssh 別名新增機器（替換 `worker-ssh`）：

```sh
airship host add box-a --ssh worker-ssh
airship doctor --mesh
airship start remote-helper --runtime codex --host box-a --cwd /path/to/repo
airship status --host all
```

`host add` 部署 Airship；執行環境的安裝和登入仍由你完成。先執行 `airship move check helper --to box-a` 檢查，再用 `airship move helper --to box-a` 移轉。`airship evacuate box-a --dry-run` 可預覽撤離，預設排除協調器，除非明確要求包含。參見[移轉與復原](../../docs/spec/moves.md)。

## 權限

每台主機預設採用 **Asks first（先詢問）**（`ask`）。Claude 使用 `acceptEdits`：一般編輯可直接執行，超出允許範圍的指令會詢問。Codex 使用 workspace-write 沙箱和依需求核准。對話框會暫停工作並標示為需要你處理；非互動式任務通道會在結果中報告被拒絕的操作，不會等待提示輸入。

**Full Access（無人值守）** 取消執行環境核准和沙箱。工具擁有目前使用者的存取權限，包括憑證和網路服務。這是逐主機的選擇；限制人工問題只能由人回答的機制並非安全沙箱。啟用前先檢查：

```sh
airship host set box-a --permissions unattended --dry-run
airship host set box-a --unattended on --confirm "unattended box-a" --apply idle
# Return to asks-first; affected units restart when next ready.
airship host set box-a --unattended off --apply idle
airship host permissions
```

變更在重新啟動後生效：`--apply idle` 等待同一對話的下一個就緒點；`--apply now` 會中斷目前回合。不指定 `--apply` 時，放寬權限要等到下次重新啟動。重新啟動前請檢視單元的權限標示。原地接管的工作階段會跳過；無法連接的主機保留上次策略並標為過期。移轉使用目標主機策略。**Auto-review（自動審核）**（`auto`）在支援時使用執行環境核准審核，否則回退到 `ask`。應用程式中的主機 Permissions 面板提供相同控制並展示影響。參見[權限模式](../../docs/spec/config.md#6-permission-modes-and-full-access)。

## 框架

內建 `default` 框架提供協調工作指引、build/review/resolve/gate 任務通道、層級、執行器、更新文字和 tick 檢查。可用 `airship role ls` 和 `airship framework describe` 檢視。協調器協調工作；任務通道執行範圍明確的任務；代理程式是通用工作階段。協調器啟用上下文更新；任務通道不能發起人工決定請求。tick 負責健康檢查、訊息傳遞、重新啟動和框架檢查；`tick --fast` 執行頻繁檢查。

使用 `framework new` 擴展模組，`framework eject` 匯出獨立完整副本，或用 `framework use` 選擇目錄。`airship framework use none` 保留工作階段、人工決定、更新和移轉功能。一般指令任務通道可用 `airship lane run checks -- make test` 執行。參見[框架範例](../../docs/framework-example.md)。

## 從代理程式和腳本呼叫

`airship guide` 根據呼叫方和目前組態提供說明。`airship commands --json` 列出指令、旗標、結構描述和 `agent_safe` 中繼資料。請使用就緒檢查，不要直接向 tmux 輸入：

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

將 `decision_id` 設為回傳的 id。代理程式絕不能回答人工決定或偽造操作人員訊息。人可以在應用程式中作答，也可以在外部 shell 執行 `airship answer <decision-id> --accept --operator`。

JSON 使用 `airship/v1` 回應封裝：包含 `ok`、`data`、`warnings`，失敗時包含帶 `kind`、`code`、`message`、`hint` 的 `error`。串流指令先輸出事件，再輸出最終回應封裝；狀態監視持續執行，直到被停止。除 `attach` 外，指令都不會互動式詢問。結束代碼 0 表示成功；1–4 對應內部、使用方式、容量和未找到錯誤，5–9 對應未就緒、拒絕、不可達、部分結果和歧義，10–13 對應移轉復原或進行中，14 對應框架錯誤。請處理 `error.code` 和提示，切勿盲目重試寫入操作。參見[通訊協定](../../docs/protocol.md)和 [CLI 參考](../../docs/cli.md)。

## 模型與上下文

預設由各執行環境選擇模型。從已安裝的 CLI 查詢可用 id：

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

將 `<model>` 替換為所選模型。用 `--host box-a` 設定主機預設值，或用 `start --model` / `--effort` / `--ctx-limit` 設定單個單元。`models ctx` 控制更新或壓縮門檻，而非最大上下文視窗。若無法發現視窗大小，將 `models.<runtime>.windows` 設為模型 id 到 token 數的 JSON 映射。預設值影響後續啟動；用 `airship set` 修改已有單元。參見[模型與上下文解析](../../docs/spec/config.md#7-models-and-context)。

## 文件與貢獻

- [CLI 參考](../../docs/cli.md) · [JSON 協定](../../docs/protocol.md)
- [架構](../../docs/spec/00-architecture.md) · [組態](../../docs/spec/config.md) · [執行環境](../../docs/spec/runtimes.md)
- [框架範例](../../docs/framework-example.md) · [移轉](../../docs/spec/moves.md) · [Mac 應用程式](../../docs/spec/app.md) · [測試](../../docs/spec/testing.md)
- [貢獻指南](../../CONTRIBUTING.md) · [代理程式指引](../../AGENTS.md) · [翻譯](../../docs/i18n/CONTRIBUTING.md)
- [發布](../../docs/releasing.md) · [私密漏洞報告](../../SECURITY.md)

Run `make test`, `make lint-boundary`, `make scrub`, `make e2e` and `make release-artifacts`; app changes also need `swift build` and `swift test` from `app/`. Tests isolate homes, runtimes and tmux sockets. Native containment and acceptance checks live in `xtask/`; executable tests require isolated fixture homes and inherited containment.

## 授權條款

[MIT](../../LICENSE)。終端機相依套件的授權條款見[第三方聲明](../../THIRD_PARTY_NOTICES.md)。由 Marker 打造。
