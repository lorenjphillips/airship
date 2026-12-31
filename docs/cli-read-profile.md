# Local CLI reads with 100 simultaneous idle agents

Against #514 (`1ccdbdf4`), median `ls` latency fell 50% and p95 fell 26%. Median service CPU per list fell 66%. The earlier idle p95 figures of 34 ms for `ls` and 10 ms for `show` were lower than either run here. Their sampling conditions are unknown.

## Results

Each cell shows nearest-rank p50 / p95. Times are milliseconds, resident memory is MiB. The local watch rows measure a new watch through its first snapshot. The heartbeat rows measure successive intervals on a single open watch.

| Read | Build | Wall | Client CPU | Service CPU | Client RSS | Service RSS |
|---|---|---:|---:|---:|---:|---:|
| `ls` | #514 | 39.49 / 52.78 | 8.59 / 9.39 | 30.07 / 41.22 | 11.89 / 12.14 | 64.89 / 67.58 |
| `ls` | Cache only | 19.64 / 49.59 | 8.44 / 9.49 | 10.36 / 40.22 | 12.23 / 12.53 | 65.34 / 67.31 |
| `ls` | Final | 19.66 / 39.23 | 8.54 / 9.61 | 10.13 / 40.69 | 12.16 / 12.53 | 66.17 / 68.06 |
| `status` | #514 | 18.39 / 27.71 | 7.93 / 8.98 | 10.24 / 19.47 | 10.84 / 11.23 | 65.28 / 67.58 |
| `status` | Final | 18.10 / 28.67 | 7.81 / 9.16 | 10.15 / 21.06 | 10.89 / 11.14 | 66.25 / 68.06 |
| Local watch | #514 | 15.98 / 24.19 | 7.53 / 8.43 | 7.94 / 16.18 | 10.75 / 11.25 | 64.55 / 67.58 |
| Local watch | Final | 15.88 / 23.90 | 7.50 / 8.47 | 7.83 / 17.76 | 10.88 / 11.36 | 66.27 / 68.06 |
| `show` | #514 | 11.22 / 14.45 | 5.46 / 6.02 | 4.84 / 9.33 | 8.39 / 8.67 | 64.47 / 67.58 |
| `show` | Final | 11.11 / 14.23 | 5.45 / 5.99 | 4.84 / 9.28 | 8.59 / 8.89 | 66.28 / 68.06 |
| Heartbeat | #514 | 2000.02 / 2002.59 | 0.20 / 29.29 | 38.03 / 136.81 | 22.09 / 22.77 | 66.63 / 67.17 |
| Heartbeat | Final | 2000.13 / 2001.82 | 0.25 / 26.66 | 43.00 / 129.32 | 20.45 / 20.88 | 67.31 / 67.42 |

## What changed

At #514, `ls` and `status` both returned about 195 KB. Median client CPU was similar, but `ls` spent 30.1 ms of service CPU against 10.2 ms for `status`. For each stub unit the list path requested the projection, title, queue, session state and pending policy separately. A full list of 100 agents repeated roughly 500 storage requests even when nothing had changed.

The service now retains one set of base list rows per unit context, keyed by unit ID and the full completed store revision. Title, queue and runtime changes can leave the unit revision unchanged. The full revision must match across snapshot selection and again before the service saves rows. A late reader cannot overwrite a newer revision. The budget is 512 KiB of serialized rows. The in-memory JSON trees and map have additional overhead.

Filtering still runs before reading rows. The cache skips file-backed command results and expiring usage limits. The service still computes move details, capabilities, wait reasons, framework data and lane status per request. Reusing the bounded public status response could lose list fields and stopped rows. The existing mid-turn rename test now checks `ls` immediately before and after a title change and after clearing it.

The cache alone left p95 latency near 50 ms. The final version polls up to four independent row reads together in the requesting task and keeps input order. This reduced p95 by another 10.4 ms in this sample. List service CPU at p95 remained close to 41 ms. The list's p95 service RSS rose 0.48 MiB and client peak RSS rose 0.39 MiB.

## Limits

These are single runs on an 8 GB M1 Mac mini using native arm64 Rust 1.99.1, two build jobs, Python 3.9.6 and psutil 7.2.2. An advisory compiler reservation and process sampling were used. A preliminary run with compiler overlap was discarded. No compiler was observed during the reported runs. The measurements do not control background work or allocator state across disposable services.

Status p95 wall time rose 0.96 ms. Status and watch startup p95 service CPU each rose about 1.6 ms. The other commands' medians were close across runs. No speedup is claimed for them. The profile covers local JSON reads of idle agents. It excludes active turns, simultaneous client bursts, remote fan-out, delivery time and GUI rendering. CPU between heartbeats includes any intervening host updates. The profile does not isolate their causes.

## Method

The opt-in profile extends the existing `cached_cli_reads` soak fixture. Run it on each revision with the same harness, toolchain, native release profile and host. Use Python 3.9 or later with psutil only for the resource profile. The usual benchmark and test suite have no Python dependency.

```sh
uv venv target/profile-env
uv pip install --python target/profile-env/bin/python psutil==7.2.2
export AIRSHIP_TEST_NO_SERVICES=1 CARGO_BUILD_JOBS=2 AIRSHIP_BENCH=1
export AIRSHIP_PROFILE_PYTHON="$PWD/target/profile-env/bin/python"
export TMPDIR="$(mktemp -d /tmp/hp.XXXXXX)"
cargo test --locked --release -p airship --test soak -- --ignored --exact cached_cli_reads --nocapture </dev/null
```

The service starts 100 named stub agents in a disposable home with a private tmux socket and a 250 ms tick. Sampling starts when all 100 are idle. Each command gets one warmup, then 100 rounds in the same order. Each round shows a different agent. Each multi-unit response must contain exactly the expected names. A separate local watch stays open for 20 two-second heartbeat intervals.

Wall time runs from before spawning the JSON CLI to stdout EOF or the first complete watch line. Parsing and verification are outside the timer. The harness stops each first-frame watcher after reading its snapshot. Client CPU and peak resident memory come from wait4. Service CPU is the process user plus system time delta across the request, including concurrent background work. Service RSS is sampled after the request. Both persistent watch processes use CPU deltas and end-of-interval RSS from psutil. RSS excludes other processes such as tmux and the agents. The last row reports heartbeat spacing, which includes the requested two seconds.
