# Completion pass reads (#628)

Run `AIRSHIP_TEST_NO_SERVICES=1 cargo test -p airship --lib completion_pass_cost -- --ignored --nocapture </dev/null` on a quiet host. Each sample times one call to `completions::pass` in a debug test build on an M4. The test opens a fresh scratch service with four live lanes and one owner. For forwarding, the owner is a qualified peer ID on the source. No network send is due. Each closed lane has a finished current `_finish` step and a matching `reported_launch`.

Setup, opening the writer and rebuilding its temporary index are outside the timer. The submission probe counts all store requests, including completion batches. Unit rows count the units loaded for the pass. The test checks this count by repeating the candidate read after timing on the unchanged store. Lane lookups count the IDs sent for result and receipt checks, including those removed by the receipt predicate. These are logical row counts, excluding SQLite page and index accesses.

## Before

On `b92b1cbc` the first pass after opening used the general unit snapshot. At 10,000 closed lanes it hit the 10,000 **total** unit limit and scheduled a retry before reading any results. The extra 9,995 case fits both paths. The baseline fixture stored just the receipt field in the session JSON. The checked-in test also supplies default session fields.

| Closed | Path | Wall ms | Requests | Unit rows | Batches | Lane lookups |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 1,000 | Local | 33.96 | 129 | 1,005 | 126 | 1,004 |
| 1,000 | Forward | 30.37 | 127 | 1,004 | 126 | 1,004 |
| 9,995 | Local | 736.74 | 1,253 | 10,000 | 1,250 | 9,999 |
| 9,995 | Forward | 564.82 | 1,251 | 9,999 | 1,250 | 9,999 |
| 10,000 | Local | 170.24 | 1 | 10,001 (failed) | 0 | 0 |
| 10,000 | Forward | 172.01 | 1 | 10,001 (failed) | 0 | 0 |

## With the candidate index

Times below are medians of three independent single-pass runs. Counts were identical across the runs. The baseline above used one run. Timing varied, particularly on the first local pass at 1,000 closed lanes (3.57–23.06 ms). The regression assertions cover the read counts.

| Closed | Path | Wall ms | Requests | Unit rows | Batches | Lane lookups |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 1,000 | Local | 4.99 | 4 | 5 | 1 | 4 |
| 1,000 | Forward | 3.03 | 2 | 4 | 1 | 4 |
| 9,995 | Local | 4.49 | 4 | 5 | 1 | 4 |
| 9,995 | Forward | 3.50 | 2 | 4 | 1 | 4 |
| 10,000 | Local | 3.09 | 4 | 5 | 1 | 4 |
| 10,000 | Forward | 3.24 | 2 | 4 | 1 | 4 |

The bound is open units plus candidates and their direct owners. A full framework tick still needs the general snapshot for unrelated checks such as gate history. Its completion checks use the same candidate filter. The existing size limits still apply if the active and unreported set itself is too large.

### Which rows decide delivery

The sole writer builds a temporary SQLite index once when it opens. This costs one pass over saved units and avoids a persistent schema change. Triggers refresh the affected unit inside transactions that change the launch, spec, phase, close time, session receipt or append a finish step. A rollback restores the prior entry. A restart reconstructs it from committed rows.

* A candidate is a runner lane in `units` with a parent. Its current `launch_id` must differ from `unit_session_state.payload.reported_launch` for that unit. A missing state or receipt qualifies. A receipt from a previous launch leaves the current launch eligible.
* Keep open candidates even before a finish step exists. Keep closed candidates with a stopped phase, saved runner failure, plain command result source, or completed `runner_steps` row for that unit, current launch and `_finish` key. This preserves the settling, failed-launch and file-backed command paths.
* Load all open units for owner eligibility, plus candidates and their direct parents by ID, including closed parents for move routing. Only pending IDs enter result batches. The lineage checks still exclude stop intents and moved sources.
* The batch query checks the current receipt again. It reads the latest `_finish` revision only when the launch matches, `unfinished=0` and the payload marks the result finished. The existing runner failure fallback, plain command file read, settled interruption handling and forwarding cutoff still apply.
* Local enqueue and the receipt commit together. Forwarding keeps its destination deduplication and records the source receipt after acknowledgment. Neither indexing a lane nor reading its result acknowledges it.
