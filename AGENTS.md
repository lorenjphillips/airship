# airship: contributor guide

Read `docs/spec/00-architecture.md` and `docs/spec/cli.md` first; they are the authorities.
The other specs in `docs/spec/` go deeper on one area each. The wire contract for clients is
`docs/protocol.md`.

## Rules (full list: 00-architecture.md §10)

- **Python 3.12+, stdlib only.** No third-party imports in `airship/`.
- **Layers.** A module imports only from its own layer or lower ones (00-architecture.md §7);
  `tests/test_boundary.py` enforces this.
- **Library code never prints or exits.** Raise `airship.errors.AirshipError`; only
  `airship/cli/main.py` writes envelopes and exit codes. Reuse an exit kind; add a new
  `error.code` to the registry in `errors.py` and `cli.md` §3.2.
- **One catalog.** Every command and flag lives in `airship/cli/catalog.py`.
- **Never prompt.** `attach` is the only interactive command.
- **Core is policy-free.** No default-framework role or tier names, `gh`, `ASSUMED` or
  `BLOCKED` in `core/`, `runtimes/`, `moves/`, `repo/`; no runtime-name branching outside
  `runtimes/`. No concrete model ids anywhere outside test fixtures.
- **Paths** come from `airship/paths.py`; shared files are written with `airship/store.py`.
- **Frozen signatures.** Public signatures are recorded in `tests/contract_signatures.json`.
  Change one deliberately, then run `python3.12 -m tests.test_contract --update`.
- **Scrub.** No personal names, private hosts, home paths, company product details or dated
  history in code, docs, fixtures or commit metadata.

## Commands

The marketing website is maintained in a separate private project. Do not add website
source or Cloudflare configuration here, or deploy `airship.party` from this repository.
The product's installer and release links remain stable public interfaces.

```sh
make test            # all tests (python3.12+)
make lint-boundary   # layering and policy-free core
make scrub           # scrub scan of the tree and history
make zipapp          # dist/airship.pyz
make release-artifacts # zipapp, installer and checksums
make e2e             # disposable multi-host runtime matrix
```

Tests run with stdin closed, timeouts, throwaway `HOME` and `AIRSHIP_HOME`, fake
runtimes and explicit disposable tmux sockets. Never touch real `~/.claude`, `~/.codex`,
`~/.claude.json`, `~/.airship`, `~/Applications`, `~/Library/LaunchAgents`, launchd,
systemd's real user domain or existing tmux sockets. Smoke-test setup with
`init --no-scheduler`. The bootstrap preserves `AIRSHIP_TEST_NO_SERVICES=1` in child
processes; scheduler unit tests must inject a simulated `util` runner. A temporary
HOME does not isolate a native service domain.

For the Mac app, read `app/AGENTS.md` and the binding `docs/design/system.md`.
Use `app/build.sh --no-open` with a temporary `AIRSHIP_APP_DEST`. Use synthetic mock
previews; never start real runtimes or change login services to test UI.

Keep `docs/cli.md` generated from the catalog, and update docs and schemas alongside
behavior changes. Release procedures and signing secrets are in `docs/releasing.md`.
See `CONTRIBUTING.md` for checks and `SECURITY.md` for private vulnerability reporting.
