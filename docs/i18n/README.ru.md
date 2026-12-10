<!-- Translated from README.md; source-blob: cddcd73091015bb3be4bf84184792da26ced79ad -->
<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../brand/lockup-dark.svg">
  <img src="../../brand/lockup.svg" alt="airship" width="280">
</picture>

Запускайте агентов Claude Code и Codex на своих машинах через один CLI и нативное приложение для Mac.

[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](../../LICENSE)
[![Platforms: macOS and Linux](https://img.shields.io/badge/platform-macOS%20%7C%20Linux-lightgrey)](#установка)
[![Rust 1.99](https://img.shields.io/badge/rust-1.99-orange?logo=rust)](../../rust-toolchain.toml)
[![Swift 6](https://img.shields.io/badge/swift-6-F05138?logo=swift&logoColor=white)](../../app/AGENTS.md)
[![Runtimes: Claude Code and Codex](https://img.shields.io/badge/runtimes-Claude%20Code%20%7C%20Codex-D97757)](#быстрый-старт-за-пять-минут)
[![PRs welcome](https://img.shields.io/badge/PRs-welcome-brightgreen)](../../CONTRIBUTING.md)

[English](../../README.md) · [简体中文](README.zh-CN.md) · [繁體中文](README.zh-TW.md) · [日本語](README.ja.md) · [한국어](README.ko.md) · [Español](README.es.md) · [Português](README.pt-BR.md) · [Deutsch](README.de.md) · [Français](README.fr.md) · **[Русский](README.ru.md)** · [Tiếng Việt](README.vi.md) · [Türkçe](README.tr.md)

</div>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-chat-dark.png">
  <img src="../../docs/images/readme-chat-light.png" alt="Чат с diff инструмента и агентами на нескольких хостах">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-explorer-dark.png">
  <img src="../../docs/images/readme-explorer-light.png" alt="Чат с Explorer и ссылками на файлы в поле ввода">
</picture>

<details>
<summary>Подтверждения в чате и общий список обращений</summary>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-approval-dark.png">
  <img src="../../docs/images/readme-approval-light.png" alt="Чат приостановлен на карточке подтверждения с пронумерованными вариантами">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-hosts-dark.png">
  <img src="../../docs/images/readme-hosts-light.png" alt="Главное окно с несколькими хостами, юнитами и вопросами для человека">
</picture>

</details>

## Возможности

- **Агенты продолжают работать.** Управляйте сеансами (юнитами) в tmux на macOS и Linux локально или по ssh. Без ретранслятора, аккаунта Airship и демона Airship.
- **Работайте в нативном чате.** Читайте переписку, изучайте diff инструментов и отвечайте на запросы подтверждения прямо в чате. Терминал доступен в один клик. Просматривайте локальные файлы и перетаскивайте их в чат; загрузка на удалённый хост идёт через CLI.
- **Видите всё, что требует внимания.** Решения человека, запросы разрешений и ошибки собраны в одном списке. Агенты рекомендуют, люди отвечают, ответы передаются дословно.
- **Распределяйте работу между машинами.** Размещайте юниты с учётом свободных ресурсов, используйте Git worktree и переносите рабочие каталоги, сеансы и решения между хостами с предварительными проверками, проверкой назначения и откатом, когда это безопасно.
- **Управляйте контекстом и процессом.** Обновляйте контекст Claude с сохранённой передачей дел; сжимайте контекст Codex по заданному порогу. Используйте готовый фреймворк или свой.
- **Работайте с клавиатуры.** Меню, подсказки и палитра команд показывают сочетания клавиш по всему приложению Mac. ⌘/ открывает справочник с поиском.

## Установка

### CLI

Each host needs a native Airship release and **tmux 3.2+**, plus an installed, authenticated Claude Code and/or Codex CLI. Remote hosts need noninteractive ssh key authentication; connection settings stay in your ssh config. A local-only setup needs no ssh. Git is required for worktrees and Git workspace moves; the default framework's GitHub lanes also need authenticated `gh`. The CLI is built from the root Rust workspace and needs no Python interpreter.

```sh
curl -fsSL https://airship.party/install.sh | sh
export PATH="$HOME/.airship/bin:$PATH"
```

The installer verifies `SHA256SUMS`, installs the matching native executable, then initializes Airship, including the periodic tick and tmux service. Add the PATH line to your shell startup file; the installer does not edit it.

Чтобы сначала проверить план настройки:

```sh
curl -fsSL https://airship.party/install.sh | sh -s -- --no-init
airship init --dry-run
airship init
```

Используйте `init --no-scheduler`, чтобы запускать tick самостоятельно. Последующие `init` сохраняют этот выбор; `init --scheduler` снова включает планировщик. Настройка записывает интеграции в `~/.airship/install.json`. `uninstall --keep-data` удаляет записанные и не изменённые интеграции и отказывается удалять работающие юниты без явного запроса. См. [настройку и удаление](../../docs/spec/config.md#8-files-outside-airship_home-and-uninstall).

For offline release files, put the platform executable and `SHA256SUMS` together and use `install.sh --from` with that directory, or supply an HTTPS release base URL. From source:

```sh
make release-artifacts PLATFORM=macos-arm64
sh dist/install.sh --from dist
```

Build the CLI directly with `cargo build --release -p airship`; the executable is `target/release/airship`. Native release platforms are `macos-arm64`, `macos-x86_64`, `macos-universal`, `linux-x86_64` and `linux-aarch64`.

### Приложение для Mac

Требуется **macOS 15+**. Скачайте `Airship-<version>.dmg` из [GitHub Releases](https://github.com/lorenjphillips/airship/releases/latest), перетащите Airship в Applications, откройте установленную копию и выберите **Install and set up**. Приложение содержит соответствующий CLI, проверяет Airship CLI и tmux и объясняет, каких зависимостей не хватает. Выберите System, Light или Dark в Settings → Appearance.

Для Homebrew скачайте cask релиза и установите локальный файл:

```sh
curl -fsSL https://github.com/lorenjphillips/airship/releases/latest/download/airship.rb -o airship.rb
brew install --cask ./airship.rb
```

См. [использование локальных cask](https://github.com/Homebrew/homebrew-cask/blob/main/USAGE.md). DMG и cask доступны после публикации подписанного релиза; неподписанные артефакты CI предназначены для разработки. Сборка из исходников требует Swift 6 и macOS SDK; тесты приложения и универсальные релизы требуют полного Xcode:

```sh
make release-artifacts PLATFORM=macos-universal
app_dest=$(mktemp -d)
AIRSHIP_APP_DEST="$app_dest" app/build.sh --no-open
open "$app_dest/Airship.app"
```

Сборки из исходников по умолчанию имеют ad-hoc подпись. См. [руководство по приложению](../../app/AGENTS.md), [дизайн-систему](../../docs/design/system.md) и [среду синтетических превью](../../app/Preview/README.md). Все скриншоты выше используют синтетические данные.

## Быстрый старт за пять минут

Попробуйте процесс без учётных данных и CLI агента. Тур создаёт временные юниты и файлы, показывает принятие решений и дословную доставку ответов, затем всё очищает:

```sh
airship tour --runtime stub
```

Для реальной работы выполните аутентификацию в среде исполнения и запустите из репозитория:

```sh
airship start helper --runtime claude --cwd "$PWD" --prompt "Explain this repository"
airship status
airship attach helper
# Detach with Ctrl-b, then d; the agent keeps running.
airship send helper --text "List the next three useful improvements" --queue
```

Для Codex укажите `--runtime codex`. Добавьте машину через существующий ssh-псевдоним (замените `worker-ssh`):

```sh
airship host add box-a --ssh worker-ssh
airship doctor --mesh
airship start remote-helper --runtime codex --host box-a --cwd /path/to/repo
airship status --host all
```

`host add` развёртывает Airship; установка среды исполнения и вход в неё остаются вашей задачей. Выполните `airship move check helper --to box-a`, затем `airship move helper --to box-a`. `airship evacuate box-a --dry-run` показывает план эвакуации и по умолчанию исключает оркестраторы, если их явно не запросить. См. [перенос и восстановление](../../docs/spec/moves.md).

## Разрешения

Каждый хост по умолчанию работает в режиме **Asks first (сначала спросить)** (`ask`). Claude использует `acceptEdits`: обычные правки могут выполняться сразу, а команды за пределами разрешённого требуют подтверждения. Codex использует песочницу workspace-write и подтверждения по запросу. Диалоги приостанавливают работу и отображаются как требующие внимания; неинтерактивные задачи сообщают об отклонённых действиях в результатах, а не ждут ввода.

**Full Access (без присмотра)** отключает подтверждения и песочницу среды исполнения. Инструменты получают доступ вашего пользователя, в том числе к учётным данным и сетевым службам. Режим выбирается для каждого хоста; защита ответов человека не является песочницей безопасности. Проверьте изменение перед включением:

```sh
airship host set box-a --permissions unattended --dry-run
airship host set box-a --unattended on --confirm "unattended box-a" --apply idle
# Return to asks-first; affected units restart when next ready.
airship host set box-a --unattended off --apply idle
airship host permissions
```

Изменения вступают в силу после перезапуска: `--apply idle` ждёт следующего состояния готовности в той же беседе; `--apply now` прерывает текущий ход. Без `--apply` ослабление ограничений ждёт следующего перезапуска. До него проверяйте значок юнита. Сеансы, принятые под управление на месте, пропускаются; недоступные хосты сохраняют последнюю политику и помечаются как устаревшие. При переносе действует политика назначения. **Auto-review (автопроверка)** (`auto`) использует проверку подтверждений среды исполнения, если она поддерживается, иначе возвращается к `ask`. Панель Permissions хоста в приложении показывает те же настройки и последствия. См. [режимы разрешений](../../docs/spec/config.md#6-permission-modes-and-full-access).

## Фреймворки

Встроенный фреймворк `default` предоставляет инструкции оркестрации, рабочие линии build/review/resolve/gate, уровни, исполнители, тексты обновления контекста и проверки tick. Изучите его через `airship role ls` и `airship framework describe`. Оркестратор координирует работу; линия выполняет ограниченную задачу; агент — сеанс общего назначения. У оркестраторов включено обновление контекста; линии не могут запрашивать решения. Tick отвечает за состояние, доставку, перезапуски и проверки фреймворка; `tick --fast` выполняет частые проверки.

Расширяйте блоки через `framework new`, создавайте полную независимую копию через `framework eject` или выбирайте каталог через `framework use`. `airship framework use none` сохраняет сеансы, решения, обновление контекста и перенос. Обычные задачи с командами запускаются через `airship lane run checks -- make test`. См. [пример фреймворка](../../docs/framework-example.md).

## Управление из агентов и скриптов

`airship guide` подбирает инструкции под вызывающего и настройки. `airship commands --json` раскрывает команды, флаги, схемы и метаданные `agent_safe`. Проверяйте готовность вместо прямого ввода в tmux:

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

Присвойте `decision_id` возвращённый id. Агенты никогда не должны отвечать на решения или выдумывать сообщения оператора. Люди отвечают в приложении или из внешней оболочки через `airship answer <decision-id> --accept --operator`.

JSON использует конверт `airship/v1`: `ok`, `data`, `warnings`, а при ошибке — `error` с полями `kind`, `code`, `message`, `hint`. Потоки выводят события перед итоговым конвертом; наблюдение за состоянием продолжается до остановки. Команды не запрашивают интерактивный ввод, кроме `attach`. Код выхода 0 — успех; 1–4 — внутренние ошибки, ошибки использования, нехватка ресурсов и отсутствие объекта; 5–9 — неготовность, отказ, недоступность, частичный результат и неоднозначность; 10–13 — восстановление или ход переноса; 14 — ошибки фреймворка. Обрабатывайте `error.code` и подсказки, не повторяйте запись вслепую. См. [протокол обмена](../../docs/protocol.md) и [справочник CLI](../../docs/cli.md).

## Модели и контекст

По умолчанию каждая среда исполнения выбирает модель сама. Получайте id из установленных CLI:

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

Замените `<model>` выбранной моделью. Используйте `--host box-a` для настроек хоста или `start --model` / `--effort` / `--ctx-limit` для одного юнита. `models ctx` задаёт порог обновления или сжатия, а не максимальное окно. Если окно не удаётся определить, задайте `models.<runtime>.windows` как JSON-отображение id в число токенов. Настройки по умолчанию влияют на будущие запуски; `airship set` меняет существующий юнит. См. [определение модели и контекста](../../docs/spec/config.md#7-models-and-context).

## Документация и участие

- [Справочник CLI](../../docs/cli.md) · [Протокол JSON](../../docs/protocol.md)
- [Архитектура](../../docs/spec/00-architecture.md) · [настройка](../../docs/spec/config.md) · [среды исполнения](../../docs/spec/runtimes.md)
- [Пример фреймворка](../../docs/framework-example.md) · [перенос](../../docs/spec/moves.md) · [приложение Mac](../../docs/spec/app.md) · [тестирование](../../docs/spec/testing.md)
- [Участие](../../CONTRIBUTING.md) · [инструкции агентам](../../AGENTS.md) · [переводы](../../docs/i18n/CONTRIBUTING.md)
- [Выпуск релизов](../../docs/releasing.md) · [конфиденциальные сообщения об уязвимостях](../../SECURITY.md)

Run `make test`, `make lint-boundary`, `make scrub`, `make e2e` and `make release-artifacts`; app changes also need `swift build` and `swift test` from `app/`. Tests isolate homes, runtimes and tmux sockets. Native containment and acceptance checks live in `xtask/`; executable tests require isolated fixture homes and inherited containment.

## Лицензия

[MIT](../../LICENSE). Лицензии зависимостей терминала приведены в [уведомлениях о сторонних компонентах](../../THIRD_PARTY_NOTICES.md). Разработано Marker.
