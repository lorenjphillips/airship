# Local CLI reads with 100 idle agents

These measurements compare #514 (`1ccdbdf4`) with the original cache and four-row batching change (`5adee725`) using **Cargo release** on native arm64. Median `ls` wall time fell 50%, p95 fell 26%, and median service CPU fell 66%. Both runs exceeded the historical p95 figures of 34 ms for `ls` and 10 ms for `show`.

macOS packages use `dist` (size optimization, thin LTO, one codegen unit). Shipping performance remains unverified. Other builds were active on the host during review, so no paired `dist` or `fast` run was recorded. The measurements also predate the cache lock change below.

## Results

Cells show nearest-rank p50 / p95 in milliseconds, with RSS in MiB. Watch startup ends at the first snapshot. Heartbeat measures successive intervals on a single watch requesting two-second heartbeats.

| Read | Build | Wall | Client CPU | Service CPU | Client RSS | Service RSS |
|---|---|---:|---:|---:|---:|---:|
| `ls` | #514 | 39.49 / 52.78 | 8.59 / 9.39 | 30.07 / 41.22 | 11.89 / 12.14 | 64.89 / 67.58 |
| `ls` | 5adee725 | 19.66 / 39.23 | 8.54 / 9.61 | 10.13 / 40.69 | 12.16 / 12.53 | 66.17 / 68.06 |
| `status` | #514 | 18.39 / 27.71 | 7.93 / 8.98 | 10.24 / 19.47 | 10.84 / 11.23 | 65.28 / 67.58 |
| `status` | 5adee725 | 18.10 / 28.67 | 7.81 / 9.16 | 10.15 / 21.06 | 10.89 / 11.14 | 66.25 / 68.06 |
| Local watch | #514 | 15.98 / 24.19 | 7.53 / 8.43 | 7.94 / 16.18 | 10.75 / 11.25 | 64.55 / 67.58 |
| Local watch | 5adee725 | 15.88 / 23.90 | 7.50 / 8.47 | 7.83 / 17.76 | 10.88 / 11.36 | 66.27 / 68.06 |
| `show` | #514 | 11.22 / 14.45 | 5.46 / 6.02 | 4.84 / 9.33 | 8.39 / 8.67 | 64.47 / 67.58 |
| `show` | 5adee725 | 11.11 / 14.23 | 5.45 / 5.99 | 4.84 / 9.28 | 8.59 / 8.89 | 66.28 / 68.06 |
| Heartbeat | #514 | 2000.02 / 2002.59 | 0.20 / 29.29 | 38.03 / 136.81 | 22.09 / 22.77 | 66.63 / 67.17 |
| Heartbeat | 5adee725 | 2000.13 / 2001.82 | 0.25 / 26.66 | 43.00 / 129.32 | 20.45 / 20.88 | 67.31 / 67.42 |

List service RSS p95 rose 0.48 MiB. Cache alone yielded 19.64 / 49.59 ms for `ls`. Batching helped the tail in this sample. Other commands showed little median change, and `status` p95 rose 0.96 ms.

## Scope and method

One run per build on an 8 GB M1 Mac mini with Rust 1.99.1, Python 3.9.6 and psutil 7.2.2. No compiler was observed during sampling. The disposable service used a private tmux socket, 250 ms ticks and 100 idle stub agents. After one warmup per command, the one-off profiler ran 100 sequential rounds, rotating the agent shown and verifying list membership. A separate watch covered 20 heartbeat intervals.

Wall time includes process startup through EOF or the first watch line, excluding verification. Client CPU and peak RSS came from wait4. Service CPU includes background work during each request. Service RSS was sampled after each request. Heartbeat rows use CPU deltas and end-of-interval RSS for both processes. These runs exclude concurrent clients, active turns and remote hosts.

Both revisions retain the simpler `cached_cli_reads` soak benchmark for `ls` and `show`. It includes CLI response parsing and omits resource sampling. For a paired shipping-profile check, run on each revision on the same idle arm64 host with no competing builds.

```sh
export TMPDIR="$(mktemp -d /tmp/as.XXXXXX)"
AIRSHIP_TEST_NO_SERVICES=1 AIRSHIP_BENCH=1 CARGO_BUILD_JOBS=1 \
  cargo test --locked --profile dist -p airship --test soak -- \
  --ignored --exact cached_cli_reads --nocapture </dev/null
```

## Cache admission

A list of 100 unchanged stub agents previously repeated roughly 500 storage requests. The cache reuses base rows by unit ID and completed store revision, skipping file-backed commands and expiring limits. Four concurrent reads preserve input order.

The review change measures and clones missing rows outside the lock. The first row that exceeds the remaining 512 KiB serialized budget closes admission for that revision, so later smaller rows may also miss. All rows still appear in the response. A concurrent cache update invalidates the pending additions. JSON trees and map overhead fall outside the byte budget.
