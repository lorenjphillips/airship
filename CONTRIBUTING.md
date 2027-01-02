# Contributing

Describe the user-visible problem and expected behavior. Follow [AGENTS.md](AGENTS.md) and use the pinned Rust toolchain.

Run the local checks with the pinned toolchain on PATH:

```sh
export PATH="$HOME/.cargo/bin:$PATH"
AIRSHIP_TEST_NO_SERVICES=1 make check </dev/null
```

Cargo and `make test` default to four test threads and honor `RUST_TEST_THREADS`.
Use `RUST_TEST_THREADS=8` to stress test isolation. `make test` raises the soft
open-file limit to at least 4096.

Use paused Tokio time to test deadlines and intervals. For external work, wait for
an observable change and use a wall-clock guard to catch hangs. Keep fixtures
alive until the test explicitly releases them.

Run focused tests for the crates you change while you work. `make check-full` adds the slow service
tests, including the soak test; it runs after merges.

Run it from a local session or a gate lane. Unit tests pass over plain SSH, but the integration
tests that start a real service fail there: Airship never treats an SSH login as the operator.

Keep tests fast, synthetic and independent of live services, installed apps and real runtime homes.
Keep `docs/cli.md` generated with `cargo xtask docs --write`. For Mac app changes follow
[app/AGENTS.md](app/AGENTS.md); `make check-app` runs the contained non-GUI harnesses.
Build a development app without launching or replacing an installed copy:

```sh
app_dest=$(mktemp -d)
AIRSHIP_APP_DEST="$app_dest" app/dev.sh --no-open
```

Keep `app/.build` for development runtime resources. Set `AIRSHIP_DEV_SIGN_ID` to choose a signing identity.
GUI and preview checks require a dedicated test environment; follow the app guide's containment rules.

Preserve [MIT licensing](LICENSE) and third-party notices.
Report vulnerabilities privately through [SECURITY.md](SECURITY.md).

## Development deployment

For an intentional development deployment, use `make deploy`, plus space-separated SSH destinations
in `DEPLOY_HOSTS` (environment or gitignored `local.mk`). This updates the installed CLI and services;
it is not a test. Development deploys use `profile.fast`; shipped releases use `make release-artifacts`.
See [release procedures](docs/releasing.md) for packaging and signing.

Before building or replacing anything, deploy checks the local host and every SSH destination
using each host's installed `$AIRSHIP_HOME/bin/airship` (default `~/.airship/bin/airship`).
Each preflight line names the home checked on that host. An explicit or inherited
`AIRSHIP_HOME` is forwarded to every host. A first install requires both a confirmed
missing binary at that home and no registered service on the host. An inaccessible path
or a registered service with no binary there leaves both checks unknown.
Run `DEPLOY_DRY_RUN=1 make deploy` for the same reads
and refusal status without building or installing. These checks are a snapshot. Wait for work
to finish and avoid starting new moves or lanes during deployment.

- `move ls --active` and `move ls --attention` block deployment for active moves, frozen moves,
  pending releases and rollbacks reported within ten minutes. Both lists use move records.
  Neither detects a leftover unit lease or reservation without a corresponding listed record.
  Use `DEPLOY_ALLOW_MOVES=1` when deploying a fix for a stuck move.
  If a host has more stored move records than the list can return, deployment refuses
  until you set `DEPLOY_ALLOW_MOVES=1`, even if every move finished. Issue 691 tracks this limit.
- A lane blocks a restart when the unit in `lane ls` has phase `live` and its activity is
  anything except `idle`, `shell`, `stopped`, `done` or `failed`. Unknown activities count as
  working regardless of pull request status. A restart ends service-run lanes.
  To proceed, set `DEPLOY_ALLOW_WORKING_LANES=1` or defer
  the restart with `DEPLOY_SKIP_RESTART=1`. Skipping restart still checks moves.

Failed reads and unexpected replies block deployment until the affected check is overridden.
Each host gets `DEPLOY_TIMEOUT` seconds (default 30) for the entire preflight, including
SSH and any text listings. A failed SSH connection or an expired deadline before the checks
finish leaves both checks unknown. Text listings are for display only. A failed listing
leaves the decision unchanged. Overrides keep findings visible.

## Cached local CLI reads

Run the opt-in benchmark from a local session with tmux on PATH.

```sh
AIRSHIP_TEST_NO_SERVICES=1 AIRSHIP_BENCH=1 CARGO_BUILD_JOBS=2 CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 \
  cargo test -p airship --test soak -- cached_cli_reads --exact --ignored --nocapture </dev/null
```

The fixture times service startup through readiness, then starts 100 idle stub agents
on a private socket. After one warm-up pair, it alternates `show --json` once per
agent with `ls --json` over all 100. The nearest-rank p50 and p95 include a fresh CLI
process and harness JSON parsing for each read. Compare runs on the same machine
and build profile. There is no latency threshold.
