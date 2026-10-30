# Contributing

Read [AGENTS.md](AGENTS.md), [architecture](docs/spec/00-architecture.md),
[CLI contract](docs/spec/cli.md) and [service contract](docs/spec/service.md).
The [design system](docs/design/system.md) governs the Mac app. Describe the user-visible
problem and expected behavior; report vulnerabilities through [SECURITY.md](SECURITY.md).

Use the pinned Rust 1.99.1 toolchain, edition 2024 and root Cargo workspace. Keep Cargo.lock
committed and dependencies/features minimal. The legacy Python tree/tests are a frozen temporary
reference removed in Wave 5, not the production target or a fallback. User Python projects and
external framework hooks remain supported. Preserve native Swift clients and terminal renderer.

The single protocol catalog drives parser/help/guide/discovery/generated docs; typed records drive
schemas. Preserve observable envelopes, commands/flags, exits and runtime session IDs. Update
owning specs and schemas alongside behavior; Python signature snapshots are legacy-reference
checks, never Rust API authorities. Enforce crate/module boundaries and policy-free engine.
Libraries return errors; executable adapters render/exit. No first-party unsafe, production
unwrap/expect, stubs, broad lint suppressions or added source/doc comments. Preserve legal notices.

Native validation targets and acceptance scenarios are in [testing.md](docs/spec/testing.md).
Until replacements land, run these focused legacy-reference checks with closed stdin/timeouts:

```sh
AIRSHIP_TEST_NO_SERVICES=1 python3.12 -m unittest tests.test_catalog_drift tests.test_scrub < /dev/null
AIRSHIP_TEST_NO_SERVICES=1 make lint-boundary PYTHON=python3.12 < /dev/null
```

No new target is passing evidence until it exists and executes. Integration tests need the native
runner allowlist before any executable test lands: disposable canonical fixture homes/config,
explicit sockets, synthetic processes and injected native managers. AIRSHIP_TEST_NO_SERVICES=1
is propagated through all spawns, including cleared environments; native service mutation refuses
before effects. Temp HOME alone never isolates a user service domain. Inherited macOS sandbox-exec
containment or disposable Linux container confinement is required for every executable integration
case; unavailable guard means pending, never uncontained execution. Teardown uses only verified
owned PIDs. Never start real agent sessions, use credentials or access existing sockets to test.

For the app follow [app/AGENTS.md](app/AGENTS.md), synthetic previews, temporary AIRSHIP_APP_DEST
and --no-open. Native iOS compilation and device checks require the supported SDK; a core check
does not replace them. Client/tooling waves replace first-party Python wrappers with native tools
before final release. Do not install/replace the app or change login services during tests.

Keep examples synthetic and implementation original. Scrub before sharing; use the public
contributor identity configured in tests/scrub/identity.json. Never weaken scrub or required tests.
Report changed behavior, exact validation and remaining limitations. Contributions use the
repository's [MIT license](LICENSE); retain third-party notices. Live deployment, signing,
publishing and irreversible actions retain their existing authorization boundaries.
