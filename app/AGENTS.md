# Airship macOS client

The SwiftUI app is a thin CLI client on macOS 15+. Preserve native Swift clients, Ghostty terminals, navigation, keyboard routing and accessibility. Use shared `DesignSystem/` components and theme tokens.

Only `CLI.swift`, `Feed.swift` and `Transcript.swift` spawn local commands; set `AIRSHIP_CLIENT=app`. Attach terminals through `airship attach`; direct tmux access belongs only to the launchd helper. Tolerate missing and unknown protocol fields. Keep failures actionable with a message, hint and copyable command.

Keep drafts and attachments bound to their original unit across asynchronous work. Never submit a drop automatically. Close transcript followers on switch, hide and shutdown. Mock mode uses synthetic fixtures and never changes CLI state or durable preferences.

No unsafe code, production unwrap/expect, stubs or added source/doc comments. Preserve third-party notices and scrub identities. Never touch live services, real runtime homes, existing sockets or installed apps in tests; never run GUI or preview tests on a contributor machine.

Packaged builds require Swift 6.2+ and macOS SDK 26+. Build only with `--no-open` and a temporary `AIRSHIP_APP_DEST`. Never replace an installed app or change login services during a test.

Validate repository changes with `make check`. Keep `docs/cli.md` generated from the protocol catalog.
