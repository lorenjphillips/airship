<!-- Translated from README.md; source-blob: cddcd73091015bb3be4bf84184792da26ced79ad -->
<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../brand/lockup-dark.svg">
  <img src="../../brand/lockup.svg" alt="airship" width="280">
</picture>

하나의 CLI와 네이티브 Mac 앱으로 내 여러 머신에서 Claude Code와 Codex 에이전트를 실행하세요.

[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](../../LICENSE)
[![Platforms: macOS and Linux](https://img.shields.io/badge/platform-macOS%20%7C%20Linux-lightgrey)](#설치)
[![Rust 1.99](https://img.shields.io/badge/rust-1.99-orange?logo=rust)](../../rust-toolchain.toml)
[![Swift 6](https://img.shields.io/badge/swift-6-F05138?logo=swift&logoColor=white)](../../app/AGENTS.md)
[![Runtimes: Claude Code and Codex](https://img.shields.io/badge/runtimes-Claude%20Code%20%7C%20Codex-D97757)](#5분-빠른-시작)
[![PRs welcome](https://img.shields.io/badge/PRs-welcome-brightgreen)](../../CONTRIBUTING.md)

[English](../../README.md) · [简体中文](README.zh-CN.md) · [繁體中文](README.zh-TW.md) · [日本語](README.ja.md) · **[한국어](README.ko.md)** · [Español](README.es.md) · [Português](README.pt-BR.md) · [Deutsch](README.de.md) · [Français](README.fr.md) · [Русский](README.ru.md) · [Tiếng Việt](README.vi.md) · [Türkçe](README.tr.md)

</div>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-chat-dark.png">
  <img src="../../docs/images/readme-chat-light.png" alt="도구 변경 사항과 여러 호스트의 에이전트를 보여 주는 채팅">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-explorer-dark.png">
  <img src="../../docs/images/readme-explorer-light.png" alt="Explorer와 입력창의 파일 참조를 보여 주는 채팅">
</picture>

<details>
<summary>채팅 내 승인과 머신 전체의 수신함</summary>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-approval-dark.png">
  <img src="../../docs/images/readme-approval-light.png" alt="번호가 있는 선택지를 제공하는 인라인 승인 카드에서 멈춘 채팅">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-hosts-dark.png">
  <img src="../../docs/images/readme-hosts-light.png" alt="여러 호스트, 유닛, 사람의 판단을 기다리는 질문이 표시된 메인 창">
</picture>

</details>

## 주요 기능

- **에이전트를 계속 실행합니다.** macOS와 Linux의 tmux에서 세션(유닛)을 로컬 또는 ssh로 관리합니다. 중계 서비스, Airship 계정, Airship 데몬이 필요하지 않습니다.
- **네이티브 채팅에서 작업합니다.** 대화를 읽고 도구의 diff를 확인하며 바로 승인할 수 있습니다. 터미널은 클릭 한 번이면 열립니다. 로컬 파일을 탐색하고 채팅에 드래그하세요. 원격 업로드는 CLI를 거칩니다.
- **내가 처리할 일을 모읍니다.** 사람의 결정, 권한 대화상자, 오류를 하나의 수신함에서 확인합니다. 에이전트가 권고하고 사람이 답하면 답변이 그대로 전달됩니다.
- **여러 머신에 작업을 분산합니다.** 여유 용량에 따라 유닛을 배치하고 Git worktree를 사용하며 호스트 간에 작업 공간, 세션, 결정 요청을 이동합니다. 사전 점검과 대상 검증을 거치며 안전한 경우 롤백합니다.
- **컨텍스트와 워크플로를 관리합니다.** Claude는 인계 내용을 저장한 뒤 컨텍스트를 새로 고치고, Codex는 설정한 임계값에서 압축합니다. 기본 프레임워크를 사용하거나 직접 구성할 수 있습니다.
- **키보드로 빠르게 조작합니다.** Mac 앱의 메뉴, 툴팁, 명령 팔레트에서 단축키를 확인하세요. ⌘/를 누르면 검색 가능한 단축키 안내가 열립니다.

## 설치

### CLI

Each host needs a native Airship release and **tmux 3.2+**, plus an installed, authenticated Claude Code and/or Codex CLI. Remote hosts need noninteractive ssh key authentication; connection settings stay in your ssh config. A local-only setup needs no ssh. Git is required for worktrees and Git workspace moves; the default framework's GitHub lanes also need authenticated `gh`. The CLI is built from the root Rust workspace and needs no Python interpreter.

```sh
curl -fsSL https://airship.party/install.sh | sh
export PATH="$HOME/.airship/bin:$PATH"
```

The installer verifies `SHA256SUMS`, installs the matching native executable, then initializes Airship, including the periodic tick and tmux service. Add the PATH line to your shell startup file; the installer does not edit it.

설정 내용을 먼저 확인하려면:

```sh
curl -fsSL https://airship.party/install.sh | sh -s -- --no-init
airship init --dry-run
airship init
```

tick을 직접 관리하려면 `init --no-scheduler`를 사용하세요. 이후 `init`에서도 선택이 유지되며 `init --scheduler`로 다시 켤 수 있습니다. 연동 내역은 `~/.airship/install.json`에 기록됩니다. `uninstall --keep-data`는 기록되어 있고 수정되지 않은 연동을 제거하며, 명시적인 요청 없이 실행 중인 유닛을 제거하지 않습니다. [설정 및 제거](../../docs/spec/config.md#8-files-outside-airship_home-and-uninstall)를 참고하세요.

For offline release files, put the platform executable and `SHA256SUMS` together and use `install.sh --from` with that directory, or supply an HTTPS release base URL. From source:

```sh
make release-artifacts PLATFORM=macos-arm64
sh dist/install.sh --from dist
```

Build the CLI directly with `cargo build --release -p airship`; the executable is `target/release/airship`. Native release platforms are `macos-arm64`, `macos-x86_64`, `macos-universal`, `linux-x86_64` and `linux-aarch64`.

### Mac 앱

**macOS 15+**가 필요합니다. [GitHub Releases](https://github.com/lorenjphillips/airship/releases/latest)에서 `Airship-<version>.dmg`를 내려받아 Airship을 Applications로 드래그하세요. 설치한 앱을 열고 **Install and set up**을 선택합니다. 호환되는 CLI가 포함되어 있으며 Airship CLI과 tmux를 점검하고 누락된 의존성을 안내합니다. Settings → Appearance에서 System, Light, Dark를 선택할 수 있습니다.

Homebrew를 사용하려면 릴리스의 cask를 내려받고 로컬 파일을 설치하세요:

```sh
curl -fsSL https://github.com/lorenjphillips/airship/releases/latest/download/airship.rb -o airship.rb
brew install --cask ./airship.rb
```

[로컬 cask 사용법](https://github.com/Homebrew/homebrew-cask/blob/main/USAGE.md)을 참고하세요. DMG와 cask는 서명된 릴리스가 게시된 후 제공됩니다. 서명되지 않은 CI 산출물은 개발용입니다. 소스 빌드에는 Swift 6과 macOS SDK가 필요하며 앱 테스트와 유니버설 릴리스에는 전체 Xcode가 필요합니다:

```sh
make release-artifacts PLATFORM=macos-universal
app_dest=$(mktemp -d)
AIRSHIP_APP_DEST="$app_dest" app/build.sh --no-open
open "$app_dest/Airship.app"
```

소스 빌드는 기본적으로 ad-hoc 서명을 사용합니다. [앱 가이드](../../app/AGENTS.md), [디자인 시스템](../../docs/design/system.md), [합성 데이터 미리보기 도구](../../app/Preview/README.md)를 참고하세요. 위 스크린샷은 모두 합성 데이터를 사용합니다.

## 5분 빠른 시작

인증 정보나 에이전트 CLI 없이 워크플로를 체험하세요. 투어는 임시 유닛과 파일을 만들고 결정 요청과 답변의 원문 전달을 시연한 뒤 정리합니다:

```sh
airship tour --runtime stub
```

실제 작업에서는 런타임 인증을 마친 뒤 저장소 안에서 실행하세요:

```sh
airship start helper --runtime claude --cwd "$PWD" --prompt "Explain this repository"
airship status
airship attach helper
# Detach with Ctrl-b, then d; the agent keeps running.
airship send helper --text "List the next three useful improvements" --queue
```

Codex는 `--runtime codex`로 선택합니다. 기존 ssh 별칭으로 머신을 추가하세요(`worker-ssh`를 교체하세요):

```sh
airship host add box-a --ssh worker-ssh
airship doctor --mesh
airship start remote-helper --runtime codex --host box-a --cwd /path/to/repo
airship status --host all
```

`host add`는 Airship을 배포합니다. 런타임 설치와 로그인은 직접 해야 합니다. `airship move check helper --to box-a`로 확인한 뒤 `airship move helper --to box-a`로 이동하세요. `airship evacuate box-a --dry-run`은 대피 계획을 보여 주며, 별도로 요청하지 않으면 오케스트레이터를 제외합니다. [이동 및 복구](../../docs/spec/moves.md)를 참고하세요.

## 권한

모든 호스트는 기본적으로 **Asks first(먼저 확인)** (`ask`) 모드입니다. Claude는 `acceptEdits`를 사용하여 일반 편집은 진행할 수 있고 허용 범위를 벗어난 명령은 확인합니다. Codex는 workspace-write 샌드박스와 요청 시 승인을 사용합니다. 대화상자는 작업을 멈추고 사용자 대응 필요 상태로 표시됩니다. 비대화형 레인은 입력을 기다리지 않고 거부된 작업을 결과에 기록합니다.

**Full Access(무인 실행)** 는 런타임 승인과 샌드박스를 해제합니다. 도구는 인증 정보와 네트워크 서비스를 포함한 사용자 권한으로 실행됩니다. 호스트별로 선택하는 설정이며, 사람만 답변하도록 하는 장치는 보안 샌드박스가 아닙니다. 켜기 전에 확인하세요:

```sh
airship host set box-a --permissions unattended --dry-run
airship host set box-a --unattended on --confirm "unattended box-a" --apply idle
# Return to asks-first; affected units restart when next ready.
airship host set box-a --unattended off --apply idle
airship host permissions
```

변경은 재시작 때 적용됩니다. `--apply idle`은 같은 대화의 다음 준비 완료 시점까지 기다리고, `--apply now`는 현재 턴을 중단합니다. `--apply` 없이 권한을 완화하면 다음 재시작까지 기다립니다. 재시작 전에는 유닛 배지를 확인하세요. 제자리에서 인계받은 세션은 제외됩니다. 연결할 수 없는 호스트는 마지막 정책을 유지하며 오래된 상태로 표시됩니다. 이동 시에는 대상 호스트의 정책이 적용됩니다. **Auto-review(자동 검토)** (`auto`)는 지원되는 런타임의 승인 검토를 사용하고, 지원되지 않으면 `ask`로 전환합니다. 앱의 호스트 Permissions 시트에서도 같은 설정과 영향을 확인할 수 있습니다. [권한 모드](../../docs/spec/config.md#6-permission-modes-and-full-access)를 참고하세요.

## 프레임워크

기본 제공 `default` 프레임워크에는 오케스트레이션 지침, build/review/resolve/gate 레인, 티어, 러너, 컨텍스트 갱신 문구, tick 점검이 포함됩니다. `airship role ls`와 `airship framework describe`로 살펴보세요. 오케스트레이터는 작업을 조율하고, 레인은 범위가 정해진 작업을 수행하며, 에이전트는 일반 세션입니다. 오케스트레이터는 컨텍스트 갱신이 활성화되어 있고 레인은 사람의 결정을 요청할 수 없습니다. tick은 상태 점검, 전달, 재시작, 프레임워크 점검을 처리하며 `tick --fast`는 빈번한 점검을 실행합니다.

`framework new`로 구성 요소를 확장하고, `framework eject`로 독립적인 전체 사본을 만들거나 `framework use`로 디렉터리를 선택하세요. `airship framework use none`에서도 세션, 결정 요청, 갱신, 이동 기능은 유지됩니다. 일반 명령 레인은 `airship lane run checks -- make test`로 실행합니다. [프레임워크 예제](../../docs/framework-example.md)를 참고하세요.

## 에이전트와 스크립트에서 제어하기

`airship guide`는 호출자와 설정에 맞는 안내를 제공합니다. `airship commands --json`은 명령, 플래그, 스키마, `agent_safe` 메타데이터를 공개합니다. tmux에 직접 입력하는 대신 준비 상태 확인을 사용하세요:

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

반환된 id를 `decision_id`로 설정하세요. 에이전트는 결정 요청에 답하거나 운영자 메시지를 지어내면 안 됩니다. 사람은 앱 또는 외부 셸에서 `airship answer <decision-id> --accept --operator`로 답합니다.

JSON 응답은 `airship/v1` 엔벌로프 형식을 사용합니다. `ok`, `data`, `warnings`가 포함되며 실패 시 `kind`, `code`, `message`, `hint`를 가진 `error`가 반환됩니다. 스트림은 최종 엔벌로프 전에 이벤트를 출력하고 상태 감시는 중지할 때까지 계속됩니다. `attach`를 제외한 명령은 대화형 입력을 요구하지 않습니다. 종료 코드 0은 성공, 1–4는 내부/사용법/용량/찾을 수 없음 오류, 5–9는 준비 안 됨/거부/연결 불가/부분 결과/모호한 대상, 10–13은 이동 복구 또는 진행 중, 14는 프레임워크 오류입니다. `error.code`와 힌트를 처리하고 쓰기를 무작정 재시도하지 마세요. [통신 프로토콜](../../docs/protocol.md)과 [CLI 참조](../../docs/cli.md)를 참고하세요.

## 모델과 컨텍스트

기본적으로 각 런타임이 모델을 선택합니다. 설치된 CLI에서 id를 확인하세요:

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

`<model>`을 원하는 모델로 바꾸세요. 호스트 기본값에는 `--host box-a`를, 단일 유닛에는 `start --model` / `--effort` / `--ctx-limit`을 사용합니다. `models ctx`는 최대 창 크기가 아닌 갱신/압축 임계값을 제어합니다. 창 크기를 검색할 수 없으면 `models.<runtime>.windows`에 id와 토큰 수의 JSON 맵을 설정하세요. 기본값은 이후 실행에 적용되며 기존 유닛은 `airship set`으로 변경합니다. [모델 및 컨텍스트 결정 규칙](../../docs/spec/config.md#7-models-and-context)을 참고하세요.

## 문서와 기여

- [CLI 참조](../../docs/cli.md) · [JSON 프로토콜](../../docs/protocol.md)
- [아키텍처](../../docs/spec/00-architecture.md) · [설정](../../docs/spec/config.md) · [런타임](../../docs/spec/runtimes.md)
- [프레임워크 예제](../../docs/framework-example.md) · [이동](../../docs/spec/moves.md) · [Mac 앱](../../docs/spec/app.md) · [테스트](../../docs/spec/testing.md)
- [기여 안내](../../CONTRIBUTING.md) · [에이전트 지침](../../AGENTS.md) · [번역](../../docs/i18n/CONTRIBUTING.md)
- [릴리스](../../docs/releasing.md) · [비공개 취약점 보고](../../SECURITY.md)

Run `make test`, `make lint-boundary`, `make scrub`, `make e2e` and `make release-artifacts`; app changes also need `swift build` and `swift test` from `app/`. Tests isolate homes, runtimes and tmux sockets. Native containment and acceptance checks live in `xtask/`; executable tests require isolated fixture homes and inherited containment.

## 라이선스

[MIT](../../LICENSE). 터미널 의존성의 라이선스는 [타사 고지](../../THIRD_PARTY_NOTICES.md)를 참고하세요. Marker 제작.
