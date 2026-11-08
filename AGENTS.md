# Airship contributor guide

Rust 1.99.1, edition 2024; production code lives in `crates/`. Preserve native Swift clients and terminal rendering.

- Keep crate boundaries: protocol defines the public contract, engine is policy-free, CLI owns executable adapters, default framework owns roles and tiers. xtask depends on protocol, never engine.
- Keep runtime-name branches inside runtime adapters and concrete model IDs inside synthetic fixtures. Libraries return errors; executables render output and exit.
- The protocol command catalog owns parsing, help, discovery and schemas. Preserve `airship/v1` compatibility. Never prompt except in `attach`.
- Use engine paths. The service owns normal state writes; offline repair takes the same exclusive lock. Commit state and events atomically. Never automatically replay uncertain external effects.
- No first-party unsafe, production unwrap/expect, TODOs, stubs, broad lint suppressions or added source/doc comments. Preserve legal notices and write original code.
- Keep examples synthetic and scrub private identities, hosts, paths and secrets. Use the contributor identity in `xtask/data/scrub/identity.json` for commits.
- Never touch live services, runtime homes, existing sockets or installed apps in tests. Use synthetic runtimes, disposable homes and explicit private sockets; propagate `AIRSHIP_TEST_NO_SERVICES=1` and close stdin.
- Keep `docs/cli.md` generated with `cargo xtask docs --write`. Follow [app/AGENTS.md](app/AGENTS.md) for Mac app changes.

Validate locally with `make check`. Keep tests fast and focused on behavior.
