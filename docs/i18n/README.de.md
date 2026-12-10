<!-- Translated from README.md; source-blob: cddcd73091015bb3be4bf84184792da26ced79ad -->
<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../brand/lockup-dark.svg">
  <img src="../../brand/lockup.svg" alt="airship" width="280">
</picture>

Betreibe Claude Code und Codex auf deinen eigenen Rechnern – mit einer CLI und einer nativen Mac-App.

[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](../../LICENSE)
[![Platforms: macOS and Linux](https://img.shields.io/badge/platform-macOS%20%7C%20Linux-lightgrey)](#installation)
[![Rust 1.99](https://img.shields.io/badge/rust-1.99-orange?logo=rust)](../../rust-toolchain.toml)
[![Swift 6](https://img.shields.io/badge/swift-6-F05138?logo=swift&logoColor=white)](../../app/AGENTS.md)
[![Runtimes: Claude Code and Codex](https://img.shields.io/badge/runtimes-Claude%20Code%20%7C%20Codex-D97757)](#schnellstart-in-fünf-minuten)
[![PRs welcome](https://img.shields.io/badge/PRs-welcome-brightgreen)](../../CONTRIBUTING.md)

[English](../../README.md) · [简体中文](README.zh-CN.md) · [繁體中文](README.zh-TW.md) · [日本語](README.ja.md) · [한국어](README.ko.md) · [Español](README.es.md) · [Português](README.pt-BR.md) · **[Deutsch](README.de.md)** · [Français](README.fr.md) · [Русский](README.ru.md) · [Tiếng Việt](README.vi.md) · [Türkçe](README.tr.md)

</div>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-chat-dark.png">
  <img src="../../docs/images/readme-chat-light.png" alt="Chatansicht mit Werkzeug-Diff und Agenten auf mehreren Hosts">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-explorer-dark.png">
  <img src="../../docs/images/readme-explorer-light.png" alt="Chatansicht mit Explorer und Dateiverweisen im Eingabefeld">
</picture>

<details>
<summary>Freigaben im Chat und zentraler Posteingang</summary>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-approval-dark.png">
  <img src="../../docs/images/readme-approval-light.png" alt="An einer Freigabekarte pausierter Chat mit nummerierten Optionen">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-hosts-dark.png">
  <img src="../../docs/images/readme-hosts-light.png" alt="Hauptfenster mit mehreren Hosts, Units und menschlichen Entscheidungen">
</picture>

</details>

## Funktionen

- **Agenten laufen weiter.** Verwalte Sitzungen (Units) in tmux auf macOS und Linux, lokal oder über ssh. Ohne Relay, Airship-Konto oder Airship-Daemon.
- **Arbeite im nativen Chat.** Lies Gespräche, prüfe Werkzeug-Diffs und erteile Freigaben direkt im Chat. Das Terminal ist einen Klick entfernt. Durchsuche lokale Dateien und ziehe sie in den Chat; Uploads auf entfernte Hosts laufen über die CLI.
- **Sieh, wo du gebraucht wirst.** Ein Posteingang für menschliche Entscheidungen, Berechtigungsdialoge und Fehler. Agenten empfehlen, Menschen entscheiden, Antworten werden wortgetreu übermittelt.
- **Verteile Arbeit auf mehrere Rechner.** Platziere Units nach Kapazität, nutze Git-Worktrees und verschiebe Arbeitsverzeichnisse, Sitzungen und Entscheidungen zwischen Hosts – mit Vorabprüfung, Zielprüfung und Rollback, wenn dies sicher möglich ist.
- **Behalte Kontext und Abläufe im Griff.** Claude startet mit einer gespeicherten Übergabe in frischem Kontext; Codex komprimiert seinen Kontext bei einem konfigurierten Schwellwert. Nutze das mitgelieferte Framework oder dein eigenes.
- **Bediene die App per Tastatur.** Menüs, Tooltips und Befehlspalette zeigen überall Tastenkürzel. ⌘/ öffnet die durchsuchbare Übersicht.

## Installation

### CLI

Each host needs a native Airship release and **tmux 3.2+**, plus an installed, authenticated Claude Code and/or Codex CLI. Remote hosts need noninteractive ssh key authentication; connection settings stay in your ssh config. A local-only setup needs no ssh. Git is required for worktrees and Git workspace moves; the default framework's GitHub lanes also need authenticated `gh`. The CLI is built from the root Rust workspace and needs no Python interpreter.

```sh
curl -fsSL https://airship.party/install.sh | sh
export PATH="$HOME/.airship/bin:$PATH"
```

Das Installationsskript prüft `SHA256SUMS`, installiert das Zipapp und einen auf deinen Python-Interpreter festgelegten Wrapper und initialisiert Airship samt periodischem Tick und tmux-Dienst. Ergänze die PATH-Zeile in der Startdatei deiner Shell; das Skript verändert sie nicht.

So prüfst du die Einrichtung vorab:

```sh
curl -fsSL https://airship.party/install.sh | sh -s -- --no-init
airship init --dry-run
airship init
```

Mit `init --no-scheduler` verwaltest du Ticks selbst. Ein späteres `init` behält diese Wahl bei; `init --scheduler` aktiviert die Zeitplanung wieder. Die Einrichtung erfasst Integrationen in `~/.airship/install.json`. `uninstall --keep-data` entfernt erfasste, unveränderte Integrationen und entfernt laufende Units nur auf ausdrücklichen Wunsch. Siehe [Einrichtung und Deinstallation](../../docs/spec/config.md#8-files-outside-airship_home-and-uninstall).

For offline release files, put the platform executable and `SHA256SUMS` together and use `install.sh --from` with that directory, or supply an HTTPS release base URL. From source:

```sh
make release-artifacts PLATFORM=macos-arm64
sh dist/install.sh --from dist
```

Build the CLI directly with `cargo build --release -p airship`; the executable is `target/release/airship`. Native release platforms are `macos-arm64`, `macos-x86_64`, `macos-universal`, `linux-x86_64` and `linux-aarch64`.

### Mac-App

Erfordert **macOS 15+**. Lade `Airship-<version>.dmg` von [GitHub Releases](https://github.com/lorenjphillips/airship/releases/latest), ziehe Airship nach Applications, öffne die installierte App und wähle **Install and set up**. Die passende CLI ist enthalten; die App prüft Airship CLI und tmux und erklärt fehlende Abhängigkeiten. Wähle System, Light oder Dark unter Settings → Appearance.

Für Homebrew lade den Cask des Releases herunter und installiere die lokale Datei:

```sh
curl -fsSL https://github.com/lorenjphillips/airship/releases/latest/download/airship.rb -o airship.rb
brew install --cask ./airship.rb
```

Siehe [lokale Casks verwenden](https://github.com/Homebrew/homebrew-cask/blob/main/USAGE.md). DMG und Cask setzen ein veröffentlichtes, signiertes Release voraus; unsignierte CI-Artefakte dienen der Entwicklung. Ein Build aus dem Quellcode benötigt Swift 6 und das macOS SDK; App-Tests und universelle Releases benötigen das vollständige Xcode:

```sh
make release-artifacts PLATFORM=macos-universal
app_dest=$(mktemp -d)
AIRSHIP_APP_DEST="$app_dest" app/build.sh --no-open
open "$app_dest/Airship.app"
```

Quellcode-Builds werden standardmäßig ad-hoc signiert. Siehe [App-Anleitung](../../app/AGENTS.md), [Designsystem](../../docs/design/system.md) und [synthetische Vorschauen](../../app/Preview/README.md). Alle obigen Screenshots verwenden synthetische Daten.

## Schnellstart in fünf Minuten

Teste den Ablauf ohne Zugangsdaten oder Agenten-CLI. Die Tour erstellt temporäre Units und Dateien, demonstriert Entscheidungen und wortgetreue Zustellung und räumt anschließend auf:

```sh
airship tour --runtime stub
```

Für echte Aufgaben authentifiziere deine Laufzeitumgebung und führe die Befehle in einem Repository aus:

```sh
airship start helper --runtime claude --cwd "$PWD" --prompt "Explain this repository"
airship status
airship attach helper
# Detach with Ctrl-b, then d; the agent keeps running.
airship send helper --text "List the next three useful improvements" --queue
```

Mit `--runtime codex` wählst du Codex. Füge einen Rechner über einen bestehenden ssh-Alias hinzu (ersetze `worker-ssh`):

```sh
airship host add box-a --ssh worker-ssh
airship doctor --mesh
airship start remote-helper --runtime codex --host box-a --cwd /path/to/repo
airship status --host all
```

`host add` installiert Airship auf dem Host; Installation und Anmeldung der Laufzeitumgebung bleiben deine Aufgabe. Prüfe mit `airship move check helper --to box-a` und verschiebe mit `airship move helper --to box-a`. `airship evacuate box-a --dry-run` zeigt den Räumungsplan und schließt Orchestratoren aus, sofern sie nicht ausdrücklich angefordert werden. Siehe [Verschieben und Wiederherstellung](../../docs/spec/moves.md).

## Berechtigungen

Jeder Host startet mit **Asks first (zuerst fragen)** (`ask`). Claude verwendet `acceptEdits`: Normale Änderungen können direkt erfolgen, Befehle außerhalb der erlaubten Berechtigungen fragen nach. Codex verwendet eine workspace-write-Sandbox und Freigaben auf Anfrage. Dialoge pausieren die Arbeit und werden als handlungsbedürftig angezeigt; nichtinteraktive Lanes melden abgelehnte Aktionen im Ergebnis, statt auf Eingaben zu warten.

**Full Access (unbeaufsichtigt)** entfernt Laufzeitfreigaben und die Laufzeit-Sandbox. Werkzeuge erhalten die Zugriffsrechte deines Benutzers, einschließlich Zugangsdaten und Netzwerkdiensten. Das wird pro Host entschieden; die Beschränkung menschlicher Antworten ist keine Sicherheits-Sandbox. Prüfe die Änderung vor der Aktivierung:

```sh
airship host set box-a --permissions unattended --dry-run
airship host set box-a --unattended on --confirm "unattended box-a" --apply idle
# Return to asks-first; affected units restart when next ready.
airship host set box-a --unattended off --apply idle
airship host permissions
```

Änderungen greifen beim Neustart: `--apply idle` wartet auf den nächsten Bereitschaftspunkt im selben Gespräch; `--apply now` unterbricht den aktuellen Durchlauf. Ohne `--apply` wartet eine Lockerung auf den nächsten Neustart. Prüfe bis dahin das Berechtigungsabzeichen der Unit. An Ort und Stelle übernommene Sitzungen werden übersprungen; unerreichbare Hosts behalten die letzte Richtlinie und erscheinen als veraltet. Beim Verschieben gilt die Richtlinie des Ziels. **Auto-review (automatische Prüfung)** (`auto`) nutzt die Freigabeprüfung der Laufzeitumgebung, falls unterstützt, andernfalls `ask`. Das Permissions-Fenster des Hosts in der App zeigt dieselben Einstellungen und Auswirkungen. Siehe [Berechtigungsmodi](../../docs/spec/config.md#6-permission-modes-and-full-access).

## Frameworks

Das mitgelieferte Framework `default` liefert Orchestrierungsanweisungen, build/review/resolve/gate-Lanes, Stufen, Runner, Texte zur Kontexterneuerung und Tick-Prüfungen. Untersuche es mit `airship role ls` und `airship framework describe`. Ein Orchestrator koordiniert Arbeit, eine Lane führt eine begrenzte Aufgabe aus, ein Agent ist eine allgemeine Sitzung. Orchestratoren haben die Kontexterneuerung aktiviert; Lanes können keine Entscheidungen anfordern. Tick übernimmt Zustandsprüfungen, Zustellung, Neustarts und Framework-Prüfungen; `tick --fast` führt häufige Prüfungen aus.

Erweitere Bausteine mit `framework new`, erzeuge eine vollständige eigenständige Kopie mit `framework eject` oder wähle ein Verzeichnis mit `framework use`. `airship framework use none` behält Sitzungen, Entscheidungen, Kontexterneuerung und Verschieben bei. Reine Befehls-Lanes laufen mit `airship lane run checks -- make test`. Siehe das [Framework-Beispiel](../../docs/framework-example.md).

## Steuerung durch Agenten und Skripte

`airship guide` passt Anweisungen an Aufrufer und Einrichtung an. `airship commands --json` liefert Befehle, Flags, Schemas und `agent_safe`-Metadaten. Nutze die Bereitschaftsprüfung, statt direkt in tmux zu tippen:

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

Setze `decision_id` auf die zurückgegebene ID. Agenten dürfen niemals Entscheidungen beantworten oder Bedienernachrichten erfinden. Menschen antworten in der App oder aus einer externen Shell mit `airship answer <decision-id> --accept --operator`.

JSON verwendet das Antwortformat `airship/v1`: `ok`, `data`, `warnings` und bei Fehlern ein `error` mit `kind`, `code`, `message`, `hint`. Streams senden Ereignisse vor der abschließenden Antwort; die Statusüberwachung läuft bis zum Stoppen. Nur `attach` fordert interaktive Eingaben an. Exit-Code 0 bedeutet Erfolg; 1–4 stehen für interne, Aufruf-, Kapazitäts- und Nicht-gefunden-Fehler, 5–9 für fehlende Bereitschaft, Ablehnung, Unerreichbarkeit, Teilergebnis und Mehrdeutigkeit, 10–13 für Wiederherstellung oder Fortschritt beim Verschieben und 14 für Framework-Fehler. Beachte `error.code` und Hinweise; wiederhole Schreibvorgänge nie blind. Siehe [Übertragungsprotokoll](../../docs/protocol.md) und [CLI-Referenz](../../docs/cli.md).

## Modelle und Kontext

Standardmäßig wählt jede Laufzeitumgebung ihr Modell selbst. Ermittle IDs über die installierten CLIs:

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

Ersetze `<model>` durch deine Wahl. Verwende `--host box-a` für Host-Vorgaben oder `start --model` / `--effort` / `--ctx-limit` für eine Unit. `models ctx` steuert den Schwellwert für Erneuerung oder Komprimierung, nicht das maximale Kontextfenster. Wird kein Fenster erkannt, setze `models.<runtime>.windows` auf eine JSON-Zuordnung von IDs zu Tokenzahlen. Vorgaben gelten für zukünftige Starts; `airship set` ändert eine vorhandene Unit. Siehe [Modell- und Kontextauflösung](../../docs/spec/config.md#7-models-and-context).

## Dokumentation und Mitwirkung

- [CLI-Referenz](../../docs/cli.md) · [JSON-Protokoll](../../docs/protocol.md)
- [Architektur](../../docs/spec/00-architecture.md) · [Konfiguration](../../docs/spec/config.md) · [Laufzeitumgebungen](../../docs/spec/runtimes.md)
- [Framework-Beispiel](../../docs/framework-example.md) · [Verschieben](../../docs/spec/moves.md) · [Mac-App](../../docs/spec/app.md) · [Tests](../../docs/spec/testing.md)
- [Mitwirken](../../CONTRIBUTING.md) · [Agentenanweisungen](../../AGENTS.md) · [Übersetzungen](../../docs/i18n/CONTRIBUTING.md)
- [Releases](../../docs/releasing.md) · [vertrauliche Schwachstellenmeldungen](../../SECURITY.md)

Run `make test`, `make lint-boundary`, `make scrub`, `make e2e` and `make release-artifacts`; app changes also need `swift build` and `swift test` from `app/`. Tests isolate homes, runtimes and tmux sockets. Native containment and acceptance checks live in `xtask/`; executable tests require isolated fixture homes and inherited containment.

## Lizenz

[MIT](../../LICENSE). Die Lizenzen der Terminal-Abhängigkeiten stehen in den [Drittanbieterhinweisen](../../THIRD_PARTY_NOTICES.md). Entwickelt von Marker.
