# airship: contributor guide

Read `docs/spec/00-architecture.md` and `docs/spec/cli.md` first; they are the authorities.
`docs/spec/service.md` owns private IPC, verified identity, service lifecycle, SQLite/events,
operation recovery and offline cutover. `docs/protocol.md` is the public client contract.

## Rules

- Rust 1.99.1, edition 2024, root Cargo workspace: `crates/airship-protocol`,
  `crates/airship-engine`, `crates/airship`, `crates/airship-framework-default`, `xtask/`.
  Coordinator owns shared manifests, protocol and committed Cargo.lock.
- The Python tree `airship/` and its tests are a frozen temporary reference, removed in Wave 5;
  no new features or production fallback. Native supported paths require no Python.
  User Python projects and framework executables remain supported.
- Enforce crate/module boundaries mechanically. Engine is policy-free: no default-framework
  roles/tiers or working-method keys, no concrete model IDs outside synthetic fixtures,
  and no runtime-name branching outside runtime adapters.
- Libraries return errors, never print envelopes or exit. Reuse an exit kind and register
  new error codes in the protocol registry and `docs/spec/cli.md` together.
- One protocol command catalog owns every command/flag, parsing/help/discovery/docs,
  safety metadata, routing and output schemas. Public `airship/v1` remains compatible.
- Never prompt; attach is the only interactive command. JSON/environment are not caller proof.
- Paths come from engine paths. Service is the only normal mutable-state writer; offline
  migration/repair takes the same exclusive lock. State and event commit atomically in SQLite.
  Persist external-effect intent; uncertain terminal/hook delivery must never replay automatically.
- No first-party unsafe, production unwrap/expect, TODOs, stubs, broad lint suppressions or
  added source/doc comments. Record decisions in owning specs; preserve legal notices.
- Write original code from Airship contracts/general patterns. Do not consult/copy other
  products' repositories, code or fixtures, imitate their architecture names or name them in artifacts.
- Scrub code/docs/fixtures/commit metadata: no private names/hosts/home paths/product details
  or dated handoffs. Use configured identity from `tests/scrub/identity.json`.

## Validation and safety

Native checks are specified in `docs/spec/testing.md`; new targets must be implemented before
being claimed passed. Preserve existing reference checks until their replacements are complete:

```sh
AIRSHIP_TEST_NO_SERVICES=1 python3.12 -m unittest tests.test_catalog_drift tests.test_scrub < /dev/null
AIRSHIP_TEST_NO_SERVICES=1 make lint-boundary PYTHON=python3.12 < /dev/null
```

Tests require synthetic runtimes, disposable HOME/AIRSHIP_HOME/runtime config, explicit private
sockets, closed stdin and timeouts. The runner checks absolute and PATH executable resolution,
fixture-root symlink boundaries and owned PID teardown. Propagate AIRSHIP_TEST_NO_SERVICES=1
through every child and refuse native service mutations before effects; inject manager operations.
Temporary HOME is not isolation from launchd/systemd. Use init --no-scheduler and explicitly
started foreground fixture services. Never touch real runtime homes, existing sockets, installed
apps or live services. Native containment (inherited macOS sandbox-exec profile or disposable
Linux container) is mandatory before executable integration. Unavailable means pending; never run uncontained or mark passed.

For the Mac app read `app/AGENTS.md` and `docs/design/system.md`; build with --no-open and temporary
AIRSHIP_APP_DEST, use synthetic previews. Preserve Swift clients/native terminal. Keep docs/cli.md
generated; update owning specs/schemas with behavior. Marketing website and Cloudflare remain
outside this repository. Installer/release links are stable interfaces. See CONTRIBUTING.md,
SECURITY.md and docs/releasing.md for contribution, vulnerability and release procedures.
