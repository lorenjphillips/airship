<!-- Translated from README.md; source-blob: cddcd73091015bb3be4bf84184792da26ced79ad -->
<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../brand/lockup-dark.svg">
  <img src="../../brand/lockup.svg" alt="airship" width="280">
</picture>

ひとつの CLI とネイティブ Mac アプリで、自分のマシン上の Claude Code と Codex エージェントをまとめて動かせます。

[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](../../LICENSE)
[![Platforms: macOS and Linux](https://img.shields.io/badge/platform-macOS%20%7C%20Linux-lightgrey)](#インストール)
[![Rust 1.99](https://img.shields.io/badge/rust-1.99-orange?logo=rust)](../../rust-toolchain.toml)
[![Swift 6](https://img.shields.io/badge/swift-6-F05138?logo=swift&logoColor=white)](../../app/AGENTS.md)
[![Runtimes: Claude Code and Codex](https://img.shields.io/badge/runtimes-Claude%20Code%20%7C%20Codex-D97757)](#5-分で始める)
[![PRs welcome](https://img.shields.io/badge/PRs-welcome-brightgreen)](../../CONTRIBUTING.md)

[English](../../README.md) · [简体中文](README.zh-CN.md) · [繁體中文](README.zh-TW.md) · **[日本語](README.ja.md)** · [한국어](README.ko.md) · [Español](README.es.md) · [Português](README.pt-BR.md) · [Deutsch](README.de.md) · [Français](README.fr.md) · [Русский](README.ru.md) · [Tiếng Việt](README.vi.md) · [Türkçe](README.tr.md)

</div>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-chat-dark.png">
  <img src="../../docs/images/readme-chat-light.png" alt="ツールの差分と複数ホストのエージェントを表示するチャット">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-explorer-dark.png">
  <img src="../../docs/images/readme-explorer-light.png" alt="Explorer と入力欄のファイル参照を表示するチャット">
</picture>

<details>
<summary>チャット内の承認とマシン群の受信トレイ</summary>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-approval-dark.png">
  <img src="../../docs/images/readme-approval-light.png" alt="番号付きの選択肢がある承認カードで一時停止したチャット">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-hosts-dark.png">
  <img src="../../docs/images/readme-hosts-light.png" alt="複数のホスト、ユニット、人の判断を待つ質問が並ぶメインウィンドウ">
</picture>

</details>

## できること

- **エージェントを動かし続ける。** macOS と Linux の tmux でセッション（ユニット）を管理します。ローカルでも ssh 経由でも利用でき、中継サービス、Airship アカウント、Airship デーモンは不要です。
- **ネイティブチャットで作業する。** 会話を読み、ツールの差分を確認し、その場で承認できます。ターミナルへはワンクリック。ローカルファイルを参照してチャットにドラッグでき、リモートへのアップロードは CLI を経由します。
- **対応が必要なことを見逃さない。** 人への判断依頼、権限ダイアログ、障害をひとつの受信トレイに集約します。エージェントが提案し、人が答え、回答はそのまま届けられます。
- **マシン間で作業を分担する。** 空き容量に応じたユニット配置、Git worktree、ホスト間でのワークスペース・セッション・判断依頼の移動に対応。事前チェックと移動先の検証を行い、安全な場合はロールバックします。
- **コンテキストとワークフローを管理する。** Claude は引き継ぎ情報を保存してコンテキストを更新し、Codex は設定したしきい値で圧縮します。付属のフレームワークも独自のものも使えます。
- **キーボードで操作する。** Mac アプリのメニュー、ツールチップ、コマンドパレットにショートカットを表示。⌘/ で検索可能な一覧を開けます。

## インストール

### CLI

Each host needs a native Airship release and **tmux 3.2+**, plus an installed, authenticated Claude Code and/or Codex CLI. Remote hosts need noninteractive ssh key authentication; connection settings stay in your ssh config. A local-only setup needs no ssh. Git is required for worktrees and Git workspace moves; the default framework's GitHub lanes also need authenticated `gh`. The CLI is built from the root Rust workspace and needs no Python interpreter.

```sh
curl -fsSL https://airship.party/install.sh | sh
export PATH="$HOME/.airship/bin:$PATH"
```

The installer verifies `SHA256SUMS`, installs the matching native executable, then initializes Airship, including the periodic tick and tmux service. Add the PATH line to your shell startup file; the installer does not edit it.

設定内容を先に確認するには：

```sh
curl -fsSL https://airship.party/install.sh | sh -s -- --no-init
airship init --dry-run
airship init
```

tick を自分で管理するには `init --no-scheduler` を使います。以後の `init` でもその選択は維持され、`init --scheduler` で再び有効にできます。連携設定は `~/.airship/install.json` に記録されます。`uninstall --keep-data` は記録済みで未変更の連携設定を削除し、明示的な指定なしに実行中のユニットを削除しません。[設定とアンインストール](../../docs/spec/config.md#8-files-outside-airship_home-and-uninstall)を参照してください。

For offline release files, put the platform executable and `SHA256SUMS` together and use `install.sh --from` with that directory, or supply an HTTPS release base URL. From source:

```sh
make release-artifacts PLATFORM=macos-arm64
sh dist/install.sh --from dist
```

Build the CLI directly with `cargo build --release -p airship`; the executable is `target/release/airship`. Native release platforms are `macos-arm64`, `macos-x86_64`, `macos-universal`, `linux-x86_64` and `linux-aarch64`.

### Mac アプリ

**macOS 15+** が必要です。[GitHub Releases](https://github.com/lorenjphillips/airship/releases/latest) から `Airship-<version>.dmg` をダウンロードし、Airship を Applications にドラッグします。インストールしたアプリを開き、**Install and set up** を選びます。対応する CLI が同梱され、Airship CLI と tmux の確認と不足する依存関係の案内を行います。Settings → Appearance で System、Light、Dark を選べます。

Homebrew を使う場合は、リリースの cask をダウンロードしてローカルファイルをインストールします：

```sh
curl -fsSL https://github.com/lorenjphillips/airship/releases/latest/download/airship.rb -o airship.rb
brew install --cask ./airship.rb
```

[ローカル cask の使い方](https://github.com/Homebrew/homebrew-cask/blob/main/USAGE.md)を参照してください。DMG と cask は署名済みリリースの公開後に利用できます。未署名の CI 成果物は開発用です。ソースビルドには Swift 6 と macOS SDK、アプリのテストとユニバーサル版のリリースには完全な Xcode が必要です：

```sh
make release-artifacts PLATFORM=macos-universal
app_dest=$(mktemp -d)
AIRSHIP_APP_DEST="$app_dest" app/build.sh --no-open
open "$app_dest/Airship.app"
```

ソースビルドは標準で ad-hoc 署名されます。[アプリガイド](../../app/AGENTS.md)、[デザインシステム](../../docs/design/system.md)、[合成プレビュー環境](../../app/Preview/README.md)を参照してください。上のスクリーンショットはすべて合成データを使用しています。

## 5 分で始める

認証情報もエージェント CLI もなしで試せます。ツアーは一時的なユニットとファイルを作成し、判断依頼と回答のそのままの配信を実演した後、片付けます：

```sh
airship tour --runtime stub
```

実際の作業では、ランタイムを認証してからリポジトリ内で実行します：

```sh
airship start helper --runtime claude --cwd "$PWD" --prompt "Explain this repository"
airship status
airship attach helper
# Detach with Ctrl-b, then d; the agent keeps running.
airship send helper --text "List the next three useful improvements" --queue
```

Codex には `--runtime codex` を指定します。既存の ssh エイリアスでマシンを追加できます（`worker-ssh` を置き換えてください）：

```sh
airship host add box-a --ssh worker-ssh
airship doctor --mesh
airship start remote-helper --runtime codex --host box-a --cwd /path/to/repo
airship status --host all
```

`host add` は Airship を配置します。ランタイムのインストールとログインは自分で行います。`airship move check helper --to box-a` で確認し、`airship move helper --to box-a` で移動します。`airship evacuate box-a --dry-run` は退避をプレビューし、明示しない限りオーケストレーターを除外します。[移動と復旧](../../docs/spec/moves.md)を参照してください。

## 権限

各ホストの初期設定は **Asks first（先に確認）**（`ask`）です。Claude は `acceptEdits` を使い、通常の編集は実行できますが、許可範囲外のコマンドは確認します。Codex は workspace-write サンドボックスと必要時の承認を使います。ダイアログは作業を一時停止し、対応待ちとして表示されます。非対話型レーンは入力待ちにならず、拒否された操作を結果に記録します。

**Full Access（無人実行）** はランタイムの承認とサンドボックスを解除します。ツールには認証情報やネットワークサービスを含むユーザーのアクセス権が与えられます。ホストごとの選択です。人だけが回答できる仕組みはセキュリティサンドボックスではありません。有効化の前に確認してください：

```sh
airship host set box-a --permissions unattended --dry-run
airship host set box-a --unattended on --confirm "unattended box-a" --apply idle
# Return to asks-first; affected units restart when next ready.
airship host set box-a --unattended off --apply idle
airship host permissions
```

変更は再起動時に有効になります。`--apply idle` は同じ会話の次の準備完了時点まで待ち、`--apply now` は現在のターンを中断します。`--apply` なしの権限緩和は次の再起動を待ちます。それまではユニットのバッジを確認してください。その場で管理下に取り込んだセッションは対象外です。接続できないホストは直近のポリシーを保持し、古い状態と表示されます。移動時は移動先のポリシーを使用します。**Auto-review（自動審査）**（`auto`）は対応するランタイムの承認審査を使い、非対応なら `ask` に戻ります。アプリのホスト Permissions シートでも同じ設定と影響を確認できます。[権限モード](../../docs/spec/config.md#6-permission-modes-and-full-access)を参照してください。

## フレームワーク

付属の `default` フレームワークは、オーケストレーション用の指示、build/review/resolve/gate レーン、ティア、ランナー、更新用テキスト、tick チェックを提供します。`airship role ls` と `airship framework describe` で確認できます。オーケストレーターは作業を調整し、レーンは範囲を限定したタスクを実行し、エージェントは汎用セッションです。オーケストレーターでは更新が有効で、レーンは判断依頼を出せません。tick は健全性、配信、再起動、フレームワークのチェックを行い、`tick --fast` は頻度の高いチェックを実行します。

`framework new` で部品を拡張し、`framework eject` で独立したコピーにまとめ、`framework use` でディレクトリを選べます。`airship framework use none` でもセッション、判断依頼、更新、移動は使えます。通常のコマンドレーンは `airship lane run checks -- make test` で実行します。[フレームワークの例](../../docs/framework-example.md)を参照してください。

## エージェントやスクリプトから操作する

`airship guide` は呼び出し元と設定に合わせた手順を示します。`airship commands --json` はコマンド、フラグ、スキーマ、`agent_safe` メタデータを公開します。tmux に直接入力せず、準備完了を確認してから送信してください：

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

返された id を `decision_id` に設定します。エージェントは判断依頼に答えたり、操作者のメッセージを捏造したりしてはいけません。人はアプリ、または外部シェルの `airship answer <decision-id> --accept --operator` で回答します。

JSON は `airship/v1` エンベロープを使い、`ok`、`data`、`warnings` と、失敗時には `kind`、`code`、`message`、`hint` を含む `error` を返します。ストリームは最終エンベロープの前にイベントを出力し、状態監視は停止するまで続きます。`attach` 以外のコマンドは対話入力を求めません。終了コード 0 は成功、1–4 は内部・使用法・容量・未検出、5–9 は未準備・拒否・到達不能・部分結果・曖昧な対象、10–13 は移動の復旧または進行中、14 はフレームワークエラーです。`error.code` とヒントを処理し、書き込みを無条件に再試行しないでください。[通信プロトコル](../../docs/protocol.md)と [CLI リファレンス](../../docs/cli.md)を参照してください。

## モデルとコンテキスト

初期設定では各ランタイムがモデルを選びます。インストール済み CLI から id を調べられます：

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

`<model>` を選んだモデルに置き換えます。ホストの既定値には `--host box-a`、ユニット単位では `start --model` / `--effort` / `--ctx-limit` を使います。`models ctx` は最大ウィンドウではなく、更新・圧縮のしきい値を設定します。ウィンドウを検出できない場合は `models.<runtime>.windows` に id とトークン数の JSON マップを設定します。既定値は今後の起動に適用され、既存ユニットは `airship set` で変更できます。[モデルとコンテキストの解決](../../docs/spec/config.md#7-models-and-context)を参照してください。

## ドキュメントと貢献

- [CLI リファレンス](../../docs/cli.md) · [JSON プロトコル](../../docs/protocol.md)
- [アーキテクチャ](../../docs/spec/00-architecture.md) · [設定](../../docs/spec/config.md) · [ランタイム](../../docs/spec/runtimes.md)
- [フレームワークの例](../../docs/framework-example.md) · [移動](../../docs/spec/moves.md) · [Mac アプリ](../../docs/spec/app.md) · [テスト](../../docs/spec/testing.md)
- [貢献ガイド](../../CONTRIBUTING.md) · [エージェント向け指示](../../AGENTS.md) · [翻訳](../../docs/i18n/CONTRIBUTING.md)
- [リリース](../../docs/releasing.md) · [非公開の脆弱性報告](../../SECURITY.md)

Run `make test`, `make lint-boundary`, `make scrub`, `make e2e` and `make release-artifacts`; app changes also need `swift build` and `swift test` from `app/`. Tests isolate homes, runtimes and tmux sockets. Native containment and acceptance checks live in `xtask/`; executable tests require isolated fixture homes and inherited containment.

## ライセンス

[MIT](../../LICENSE)。ターミナル依存関係のライセンスは[サードパーティーの通知](../../THIRD_PARTY_NOTICES.md)を参照してください。開発：Marker。
