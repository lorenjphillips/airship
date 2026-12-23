# Airship macOS client

The SwiftUI app is a thin CLI client on macOS 15+. Preserve native Swift clients, Ghostty terminals, navigation, keyboard routing and accessibility. Use shared `DesignSystem/` components and theme tokens.

Only `CLI.swift`, `Feed.swift` and `Transcript.swift` spawn local commands; set `AIRSHIP_CLIENT=app`. Threads open chat-first and remember an explicit per-thread choice; the toggle reads Terminal | Chat. The Ghostty surface runs `airship attach` directly and surfaces are cached in `TerminalSurfaces.swift`. Direct tmux access belongs only to the launchd helper. Reads are gated per host and per kind so a slow host never starves another; show cached rows first and mark them stale. Tolerate missing and unknown protocol fields. Keep failures actionable with a message, hint and copyable command.

Keep drafts and attachments bound to their original unit across asynchronous work. Typing touches memory only; drafts persist debounced off the main actor and flush on switch, send and quit. File drops have one path: the decoder and `store.dropFiles(_:on:)` in `FileDrops.swift`; views only forward. Never submit a drop automatically. New sessions and pickers build on the cached `launch-options`, `projects` and `accounts ls` snapshots and never wait on a remote call to open. Close transcript followers on switch, hide and shutdown. Mock mode uses synthetic fixtures and never changes CLI state or durable preferences.

The transcript is a lazy stack, so its content height is an estimate taken from the rows on screen. Never tie its offset to that height: a bound `ScrollPosition` or a size-change scroll anchor moves the offset, which changes the rows on screen, which changes the height, and the main thread never leaves layout. Position it only with `ChatScroll.aim`, once per real cause such as an event, a viewport change or a command; an aim corrects itself a fixed number of times and only a new cause renews it. A layout callback must not write state that changes the size it measures. `ChatLayoutHarness` fails when a change does not settle.

`AIRSHIP_LIVE_CHECK=<report.json>` (with `AIRSHIP_LIVE_UNITS`, `AIRSHIP_LIVE_NEW`, `AIRSHIP_LIVE_DEAD_HOST`, `AIRSHIP_LIVE_QUERY`, `AIRSHIP_LIVE_SHOTS`) drives the real app against real services through `LiveCheck*.swift` and exits with a timing report; it is opt-in, takes every unit and host from the environment and is never part of `make check`.

No unsafe code, production unwrap/expect, stubs or added source/doc comments. Preserve third-party notices and scrub identities. Never touch live services, real runtime homes, existing sockets or installed apps in tests; never run GUI or preview tests on a contributor machine.

Keep the window structure native and controls custom from `DesignSystem/`; keep macOS 26 Liquid Glass paths compiler- and availability-gated. Packaged builds require Swift 6.2+ and macOS SDK 26+; `dev.sh` builds with any toolchain but compiles glass out below Swift 6.2. Build only with `--no-open` and a temporary `AIRSHIP_APP_DEST`. Never replace an installed app or change login services during a test.

Validate repository changes with `make check`. Keep `docs/cli.md` generated from the protocol catalog.
