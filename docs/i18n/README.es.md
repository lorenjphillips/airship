<!-- Translated from README.md; source-blob: cddcd73091015bb3be4bf84184792da26ced79ad -->
<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../brand/lockup-dark.svg">
  <img src="../../brand/lockup.svg" alt="airship" width="280">
</picture>

Ejecuta agentes de Claude Code y Codex en tus propias máquinas desde una CLI y una app nativa para Mac.

[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](../../LICENSE)
[![Platforms: macOS and Linux](https://img.shields.io/badge/platform-macOS%20%7C%20Linux-lightgrey)](#instalación)
[![Rust 1.99](https://img.shields.io/badge/rust-1.99-orange?logo=rust)](../../rust-toolchain.toml)
[![Swift 6](https://img.shields.io/badge/swift-6-F05138?logo=swift&logoColor=white)](../../app/AGENTS.md)
[![Runtimes: Claude Code and Codex](https://img.shields.io/badge/runtimes-Claude%20Code%20%7C%20Codex-D97757)](#primeros-pasos-en-cinco-minutos)
[![PRs welcome](https://img.shields.io/badge/PRs-welcome-brightgreen)](../../CONTRIBUTING.md)

[English](../../README.md) · [简体中文](README.zh-CN.md) · [繁體中文](README.zh-TW.md) · [日本語](README.ja.md) · [한국어](README.ko.md) · **[Español](README.es.md)** · [Português](README.pt-BR.md) · [Deutsch](README.de.md) · [Français](README.fr.md) · [Русский](README.ru.md) · [Tiếng Việt](README.vi.md) · [Türkçe](README.tr.md)

</div>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-chat-dark.png">
  <img src="../../docs/images/readme-chat-light.png" alt="Chat con un diff de herramienta y agentes en varios hosts">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-explorer-dark.png">
  <img src="../../docs/images/readme-explorer-light.png" alt="Chat con Explorer y referencias a archivos en el cuadro de mensaje">
</picture>

<details>
<summary>Aprobaciones en el chat y bandeja de entrada de la flota</summary>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-approval-dark.png">
  <img src="../../docs/images/readme-approval-light.png" alt="Chat detenido ante una tarjeta de aprobación con opciones numeradas">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-hosts-dark.png">
  <img src="../../docs/images/readme-hosts-light.png" alt="Ventana principal con varios hosts, unidades y decisiones humanas">
</picture>

</details>

## Qué hace

- **Mantiene los agentes en marcha.** Gestiona sesiones (unidades) en tmux en macOS y Linux, en local o por ssh. Sin intermediarios, cuenta de Airship ni demonio de Airship.
- **Ofrece un chat nativo.** Lee conversaciones, revisa los diffs de las herramientas y responde a las solicitudes de aprobación en el chat. La terminal está a un clic. Explora archivos locales y arrástralos al chat; las subidas remotas pasan por la CLI.
- **Reúne lo que necesita tu atención.** Una bandeja para decisiones humanas, diálogos de permisos y fallos. Los agentes recomiendan, las personas responden y las respuestas se entregan literalmente.
- **Distribuye el trabajo entre máquinas.** Asigna unidades según la capacidad, usa worktrees de Git y mueve espacios de trabajo, sesiones y decisiones entre hosts con comprobaciones previas, verificación del destino y reversión cuando es seguro.
- **Controla el contexto y el flujo de trabajo.** Refresca Claude con un resumen de traspaso guardado y compacta Codex al alcanzar un umbral configurable. Usa el framework incluido o el tuyo.
- **Se maneja con el teclado.** Los menús, las ayudas y la paleta de comandos muestran atajos por toda la app. Pulsa ⌘/ para abrir la referencia con búsqueda.

## Instalación

### CLI

Each host needs a native Airship release and **tmux 3.2+**, plus an installed, authenticated Claude Code and/or Codex CLI. Remote hosts need noninteractive ssh key authentication; connection settings stay in your ssh config. A local-only setup needs no ssh. Git is required for worktrees and Git workspace moves; the default framework's GitHub lanes also need authenticated `gh`. The CLI is built from the root Rust workspace and needs no Python interpreter.

```sh
curl -fsSL https://airship.party/install.sh | sh
export PATH="$HOME/.airship/bin:$PATH"
```

The installer verifies `SHA256SUMS`, installs the matching native executable, then initializes Airship, including the periodic tick and tmux service. Add the PATH line to your shell startup file; the installer does not edit it.

Para revisar primero la configuración:

```sh
curl -fsSL https://airship.party/install.sh | sh -s -- --no-init
airship init --dry-run
airship init
```

Usa `init --no-scheduler` para gestionar los ticks por tu cuenta. Las ejecuciones posteriores de `init` conservan esa elección; `init --scheduler` reactiva la programación. La configuración registra las integraciones en `~/.airship/install.json`. `uninstall --keep-data` elimina las integraciones registradas que no se hayan modificado y se niega a eliminar unidades en ejecución salvo petición explícita. Consulta [configuración y desinstalación](../../docs/spec/config.md#8-files-outside-airship_home-and-uninstall).

For offline release files, put the platform executable and `SHA256SUMS` together and use `install.sh --from` with that directory, or supply an HTTPS release base URL. From source:

```sh
make release-artifacts PLATFORM=macos-arm64
sh dist/install.sh --from dist
```

Build the CLI directly with `cargo build --release -p airship`; the executable is `target/release/airship`. Native release platforms are `macos-arm64`, `macos-x86_64`, `macos-universal`, `linux-x86_64` and `linux-aarch64`.

### App para Mac

Requiere **macOS 15+**. Descarga `Airship-<version>.dmg` desde [GitHub Releases](https://github.com/lorenjphillips/airship/releases/latest), arrastra Airship a Applications, abre la copia instalada y elige **Install and set up**. Incluye la CLI correspondiente, comprueba Airship CLI y tmux e indica las dependencias que faltan. Elige System, Light o Dark en Settings → Appearance.

Para Homebrew, descarga el cask de la publicación e instala el archivo local:

```sh
curl -fsSL https://github.com/lorenjphillips/airship/releases/latest/download/airship.rb -o airship.rb
brew install --cask ./airship.rb
```

Consulta el [uso de casks locales](https://github.com/Homebrew/homebrew-cask/blob/main/USAGE.md). El DMG y el cask necesitan una versión firmada publicada; los artefactos de CI sin firmar son para desarrollo. Compilar desde el código fuente requiere Swift 6 y el SDK de macOS; las pruebas de la app y las versiones universales requieren Xcode completo:

```sh
make release-artifacts PLATFORM=macos-universal
app_dest=$(mktemp -d)
AIRSHIP_APP_DEST="$app_dest" app/build.sh --no-open
open "$app_dest/Airship.app"
```

Las compilaciones desde el código fuente usan firma ad-hoc de forma predeterminada. Consulta la [guía de la app](../../app/AGENTS.md), el [sistema de diseño](../../docs/design/system.md) y el [entorno de vistas sintéticas](../../app/Preview/README.md). Todas las capturas anteriores usan datos sintéticos.

## Primeros pasos en cinco minutos

Prueba el flujo sin credenciales ni una CLI de agente. El recorrido crea unidades y archivos temporales, muestra las decisiones y la entrega literal de respuestas y luego lo limpia todo:

```sh
airship tour --runtime stub
```

Para trabajar de verdad, autentica tu runtime y ejecuta desde un repositorio:

```sh
airship start helper --runtime claude --cwd "$PWD" --prompt "Explain this repository"
airship status
airship attach helper
# Detach with Ctrl-b, then d; the agent keeps running.
airship send helper --text "List the next three useful improvements" --queue
```

Usa `--runtime codex` para Codex. Añade una máquina mediante un alias ssh existente (sustituye `worker-ssh`):

```sh
airship host add box-a --ssh worker-ssh
airship doctor --mesh
airship start remote-helper --runtime codex --host box-a --cwd /path/to/repo
airship status --host all
```

`host add` despliega Airship; la instalación y el inicio de sesión del runtime siguen siendo responsabilidad tuya. Comprueba con `airship move check helper --to box-a` y mueve con `airship move helper --to box-a`. `airship evacuate box-a --dry-run` muestra el plan de evacuación y excluye los orquestadores salvo que se soliciten. Consulta [movimientos y recuperación](../../docs/spec/moves.md).

## Permisos

Cada host empieza en **Asks first (preguntar primero)** (`ask`). Claude usa `acceptEdits`: puede realizar ediciones normales, pero pide permiso para comandos fuera de lo autorizado. Codex usa un sandbox workspace-write y aprobaciones bajo solicitud. Los diálogos pausan el trabajo y aparecen como pendientes de tu atención; los carriles no interactivos informan de las acciones denegadas en sus resultados en vez de esperar una respuesta.

**Full Access (sin supervisión)** elimina las aprobaciones y el sandbox del runtime. Las herramientas tienen los permisos de tu usuario, incluido el acceso a credenciales y servicios de red. Es una elección por host; la protección que reserva las respuestas a personas no es un sandbox de seguridad. Revisa antes de activarlo:

```sh
airship host set box-a --permissions unattended --dry-run
airship host set box-a --unattended on --confirm "unattended box-a" --apply idle
# Return to asks-first; affected units restart when next ready.
airship host set box-a --unattended off --apply idle
airship host permissions
```

Los cambios se aplican al reiniciar: `--apply idle` espera al siguiente punto disponible de la misma conversación; `--apply now` interrumpe el turno. Sin `--apply`, la ampliación de permisos espera al próximo reinicio. Comprueba la insignia de la unidad hasta entonces. Las sesiones adoptadas en su ubicación original se omiten; los hosts inaccesibles conservan la última política y figuran como desactualizados. Los movimientos usan la política del destino. **Auto-review (revisión automática)** (`auto`) usa la revisión de aprobaciones del runtime si está disponible y vuelve a `ask` si no lo está. El panel Permissions del host en la app muestra los mismos controles y su impacto. Consulta los [modos de permisos](../../docs/spec/config.md#6-permission-modes-and-full-access).

## Frameworks

El framework `default` incluido aporta instrucciones de orquestación, carriles build/review/resolve/gate, niveles, ejecutores, textos de refresco y comprobaciones de tick. Examínalo con `airship role ls` y `airship framework describe`. Un orquestador coordina el trabajo; un carril ejecuta una tarea acotada; un agente es una sesión general. Los orquestadores tienen el refresco activado; los carriles no pueden solicitar decisiones. Tick gestiona la salud, las entregas, los reinicios y las comprobaciones del framework; `tick --fast` ejecuta las comprobaciones frecuentes.

Amplía bloques con `framework new`, genera una copia independiente completa con `framework eject` o selecciona un directorio con `framework use`. `airship framework use none` conserva sesiones, decisiones, refresco y movimientos. Ejecuta carriles de comandos normales con `airship lane run checks -- make test`. Consulta el [ejemplo de framework](../../docs/framework-example.md).

## Control desde agentes y scripts

`airship guide` adapta las instrucciones al invocante y a la configuración. `airship commands --json` expone comandos, flags, esquemas y metadatos `agent_safe`. Usa la comprobación de disponibilidad en lugar de escribir directamente en tmux:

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

Asigna a `decision_id` el id devuelto. Los agentes nunca deben responder decisiones ni inventar mensajes del operador. Las personas responden en la app o desde un shell externo con `airship answer <decision-id> --accept --operator`.

JSON usa un sobre `airship/v1`: `ok`, `data`, `warnings` y, si falla, un `error` con `kind`, `code`, `message` y `hint`. Los flujos emiten eventos antes del sobre final; la vigilancia de estado continúa hasta detenerla. Ningún comando pide entrada interactiva salvo `attach`. El código de salida 0 indica éxito; 1–4 cubren errores internos, de uso, capacidad y elemento no encontrado; 5–9, no disponible, rechazo, inaccesibilidad, resultado parcial y ambigüedad; 10–13, recuperación o progreso de movimientos; 14, errores del framework. Gestiona `error.code` y las indicaciones; nunca reintentes escrituras a ciegas. Consulta el [protocolo de comunicación](../../docs/protocol.md) y la [referencia CLI](../../docs/cli.md).

## Modelos y contexto

Cada runtime elige su modelo de forma predeterminada. Descubre los ids con las CLI instaladas:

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

Sustituye `<model>` por tu elección. Usa `--host box-a` para valores predeterminados del host, o `start --model` / `--effort` / `--ctx-limit` para una unidad. `models ctx` controla el umbral de refresco o compactación, no la ventana máxima. Si no se detecta la ventana, configura `models.<runtime>.windows` con un mapa JSON de ids a cantidades de tokens. Los valores predeterminados afectan a nuevos inicios; `airship set` modifica una unidad existente. Consulta la [resolución de modelo y contexto](../../docs/spec/config.md#7-models-and-context).

## Documentación y contribuciones

- [Referencia CLI](../../docs/cli.md) · [Protocolo JSON](../../docs/protocol.md)
- [Arquitectura](../../docs/spec/00-architecture.md) · [configuración](../../docs/spec/config.md) · [runtimes](../../docs/spec/runtimes.md)
- [Ejemplo de framework](../../docs/framework-example.md) · [movimientos](../../docs/spec/moves.md) · [app para Mac](../../docs/spec/app.md) · [pruebas](../../docs/spec/testing.md)
- [Contribuir](../../CONTRIBUTING.md) · [instrucciones para agentes](../../AGENTS.md) · [traducciones](../../docs/i18n/CONTRIBUTING.md)
- [Publicación de versiones](../../docs/releasing.md) · [informes privados de vulnerabilidades](../../SECURITY.md)

Run `make test`, `make lint-boundary`, `make scrub`, `make e2e` and `make release-artifacts`; app changes also need `swift build` and `swift test` from `app/`. Tests isolate homes, runtimes and tmux sockets. Native containment and acceptance checks live in `xtask/`; executable tests require isolated fixture homes and inherited containment.

## Licencia

[MIT](../../LICENSE). Consulta los [avisos de terceros](../../THIRD_PARTY_NOTICES.md) para las licencias de las dependencias de la terminal. Creado por Marker.
