# Airship contributor guide

Rust 1.99.1, edition 2024; production code lives in `crates/`. Preserve native Swift clients and terminal rendering.

- Keep crate boundaries: protocol defines the public contract, engine is policy-free, CLI owns executable adapters, default framework owns roles and tiers. xtask depends on protocol, never engine.
- Keep runtime-name branches inside runtime adapters and concrete model IDs inside synthetic fixtures. Libraries return errors; executables render output and exit.
- The protocol command catalog owns parsing, help, discovery and schemas. Additive changes to `airship/v1` are free; there are no outside users, so remove a shape when a simpler one replaces it and update the app in the same change. Never prompt except in `attach`.
- Use engine paths. The service owns normal state writes; offline repair takes the same exclusive lock. Commit state and events atomically. Never automatically replay uncertain external effects.
- The service must idle near zero CPU with flat memory. Every periodic path is change-driven or has a floor interval, every long-lived collection is bounded, and spawned tasks go through `service::jobs::Jobs`. A read never blocks on an unreachable host: fan-outs return partial results inside their deadline.
- An account is a named runtime home directory. Airship never stores or copies runtime credentials; it reads identity for display and sets the runtime's home variable at launch.
- No first-party unsafe, production unwrap/expect, TODOs, stubs, broad lint suppressions or source/doc comments. `cargo xtask lint` enforces this in under a second with ratcheted counts in `xtask/data/lint/baseline.json` that may only shrink; run `make lint` after edits. Preserve legal notices and write original code.
- Keep examples synthetic and scrub private identities, hosts, paths and secrets. Use the contributor identity in `xtask/data/scrub/identity.json` for commits.
- Never touch live services, runtime homes, existing sockets or installed apps in tests. Use synthetic runtimes, disposable homes and explicit private sockets; propagate `AIRSHIP_TEST_NO_SERVICES=1` and close stdin.
- Keep `docs/cli.md` generated with `cargo xtask docs --write`. Follow [app/AGENTS.md](app/AGENTS.md) for Mac app changes.

Validate locally with `make check`; `make check-app` runs the app harnesses. Loop with `cargo check -p <crate>` and focused tests. The soak test in `crates/airship/tests/soak.rs` fails on leaked jobs, memory growth or idle CPU. Keep tests fast and focused on behavior.
