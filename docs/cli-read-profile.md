# Local CLI reads with 100 idle agents

Compared with `1ccdbdf4`, the reviewed code at `970159dd` roughly halved median list latency on all three profiles. Median service CPU time per release list fell 66%. The service used about 5.2 MiB more memory at p95 during listing in this pair. One pair cannot show whether this persists.

## Shipping profiles

Wall time in milliseconds, p50 / p95. The desktop bundle uses `dist` and service deployment uses `fast`. Both include CLI response parsing.

| Profile | Read | Before | After |
|---|---|---:|---:|
| dist | ls | 40.28 / 52.93 | 20.48 / 39.60 |
| dist | show | 10.07 / 14.49 | 10.01 / 16.58 |
| fast | ls | 38.05 / 51.64 | 19.07 / 34.40 |
| fast | show | 9.89 / 14.22 | 10.05 / 13.66 |

The historical p95 figures of 34 ms for `ls` and 10 ms for `show` remain lower. The packaged profile's `show` p95 rose 2.09 ms despite a similar median.

## Cargo release

The profiler times through EOF or the first watch snapshot, excluding JSON parsing. Entries are p50 / p95 in milliseconds for wall and CPU time, MiB for service RSS. CPU includes background work. RSS was sampled after each request.

| Read | Wall before | Wall after | Service CPU before | Service CPU after | Service RSS before | Service RSS after |
|---|---:|---:|---:|---:|---:|---:|
| ls | 39.52 / 56.71 | 19.87 / 39.28 | 30.16 / 45.14 | 10.25 / 36.77 | 64.83 / 65.91 | 70.78 / 71.14 |
| show | 11.25 / 13.32 | 11.20 / 12.52 | 4.93 / 7.51 | 4.88 / 9.57 | 64.83 / 65.91 | 70.78 / 71.14 |
| status | 18.33 / 29.56 | 18.36 / 27.61 | 10.30 / 23.03 | 10.32 / 20.40 | 64.77 / 65.91 | 70.78 / 71.14 |
| Local watch | 16.13 / 23.89 | 16.11 / 24.63 | 7.93 / 15.93 | 7.94 / 18.66 | 64.83 / 65.91 | 70.78 / 71.14 |
| Heartbeat | 1999.24 / 2002.78 | 2000.09 / 2002.85 | 35.81 / 119.66 | 37.23 / 144.70 | 65.53 / 66.70 | 71.08 / 71.33 |

## Method

One pair per profile on an 8 GB M1 Mac mini, native arm64, Rust 1.99.1. Each disposable service used a private tmux socket and 250 ms ticks. After warmup, each command ran 100 times. A separate watch covered 20 two-second heartbeat intervals. The baseline ran first for dist and release, second for fast. No compiler was observed during sampling. This measures idle agents, a single client and local reads.

Use separate disposable worktrees and target directories for each revision. Prebuild both before sampling. Repeat with `profile=fast`.

```sh
export TMPDIR="$(mktemp -d /tmp/as.XXXXXX)"
export AIRSHIP_TEST_NO_SERVICES=1 AIRSHIP_BENCH=1 CARGO_BUILD_JOBS=2
profile=dist
cargo test --locked --profile "$profile" -p airship --test soak --no-run </dev/null
cargo test --locked --profile "$profile" -p airship --test soak -- --ignored --exact cached_cli_reads --nocapture </dev/null
```

For the release measurements, use `profile=release` and set `AIRSHIP_PROFILE_PYTHON` to a disposable Python 3.9.6 interpreter with psutil 7.2.2. Before building both disposable checkouts, restore only the profiling harness from the original PR commit with `git restore --source=5adee725 -- crates/airship/tests/soak.rs crates/airship/tests/support/profile_reads.py`.

## Cache admission

A list of 100 unchanged stub agents previously repeated roughly 500 storage requests. The cache reuses base rows by unit ID and completed store revision, skipping file-backed commands and expiring limits. Four concurrent reads preserve input order.

The review change measures and clones missing rows outside the lock. The first row that exceeds the remaining 512 KiB serialized budget closes admission for that revision, so later smaller rows may also miss. All rows still appear in the response. A concurrent cache update invalidates the pending additions. JSON trees and map overhead fall outside the byte budget.
