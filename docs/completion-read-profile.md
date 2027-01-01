# Completion pass reads (issue 628)

Candidate selection loads open units, unreported candidates and their direct owners. With nothing to deliver, a completion-only pass avoids the general snapshot. The size limits still apply to the selected set. A full framework tick also requests the general snapshot and selects gate history by fetch time.

## Delivery with a long unit history (issue 646)

The general snapshot selects open units, their ancestors, the targets of unfinished close jobs and IDs that match an open name. This preserves move routing, recovery after a close and the rule that an exact ID wins over a reused name. Admission includes the proposed parent by ID so that a closed owner still blocks a new lane. The existing row and byte limits apply to the selected records. No closed units expire.

Local dispatch and the receiving host both use this snapshot. The sender of a forwarded result already verifies callers against matching process IDs or a specific launch. Since change 639, `verification_roots` selects unit states by the resulting owner IDs, and step verification starts from open units. The forwarding and receipt rules are unchanged.

The history listing seeks by recency, name, history ID or launch ID. Token usage looks up only the runtime and session pairs in the returned page. The writer seeds retained sessions on open and maintains them with the existing triggers. The derived session index reconciles its sources on first use and after a retained session is removed or reassigned. That reconciliation can walk the distinct session keys. It commits the checked revision with any cache cleanup. It never removes unit history.

Other consumers use separate indexes for prior panes, rename aliases, branch follow-up, worktree ownership and distinct directories or environments. Timed reminders read the closed launch IDs of the relevant owner to keep the same activity fingerprint when a stopped lane closes. Work for these queries depends on the requested results.

### Delivering one result on an M1

The table shows one baseline run and two runs with the fix, all in debug builds on the same machine. The baseline used `d26fd09f` with the benchmark's delivery case enabled at 10,000 and a queue and receipt check on failure. The forwarded benchmark has one owner on the peer. A separate regression puts 10,001 additional closed units on both hosts and checks that two passes enqueue exactly once.

| Closed lanes | Path | Before ms | Before source requests | After ms (two runs) | After source requests |
| ---: | --- | ---: | ---: | ---: | ---: |
| 9,995 | Local | 507.28 | 28 | 59.85, 109.11 | 28 |
| 9,995 | Forward | 97.63 | 11 | 131.12, 131.73 | 11 |
| 10,000 | Local | 313.20 (refused) | 8 | 125.88, 124.57 | 28 |
| 10,000 | Forward | 73.61 | 11 | 131.70, 131.80 | 11 |

The refused pass returned `store_busy` at the snapshot and left the queue and receipt empty. Both paths now deliver one message and record the current launch in one five-lane batch. Forwarding to a small peer already worked on the baseline. Its timing varied without a change in source requests.

## Measuring a pass

Run `AIRSHIP_TEST_NO_SERVICES=1 cargo test -p airship --lib completion_pass_cost -- --ignored --nocapture </dev/null`. Each row times one call to `completions::pass` in a debug test build. Timings vary with load. The test checks counts and delivery outcomes.

Each sample starts with four live lanes and one owner, either local or on a disposable peer connected over a private socket. Every closed lane has a finished current `_finish` step. All have matching receipts except the single pending lane in the delivery cases. The pending lane counts toward the closed total. Opening the writers, rebuilding the index and checking candidate rows happen before the timer. The test probes writer submissions during the pass and checks the queue and source receipt afterward.

Requests count store submissions, including writes. Unit rows count the rows returned for selection. Lane lookups count IDs sent for result and receipt checks. These are logical counts, excluding SQLite page and index accesses.

## Before

The baseline was a single run of a temporary test on `b92b1cbc`, before the candidate API existed. To reproduce the counts in a scratch checkout of that revision, register a test module beside `completion_tests` and use the following procedure.

1. Use `quiet`, `launch`, `completed` and `transition` to create a local planner or use the parent string `peer:planner` without a local owner. Finish and close one lane, then launch four live lanes for the same parent.
2. Drop the service. In one transaction use `copy_finished_lane` for the other closed lanes. Populate `unit_session_state` with `SELECT id,json_object('reported_launch',launch_id) FROM units WHERE closed IS NOT NULL`. The indexed fixture also supplies default state fields.
3. Reopen with `quiet` and set the context framework to `default`. Attach `writer.on_submission` to count every request and, for each `session_ops::Request::Completions`, count one batch and add `units.len()` lookups. Time the first `completions::pass` with default forwarding state. Omit the candidate calls and indexed assertions.
4. The old pass requested every unit. Count the closed lanes plus four live lanes and the local owner if present. At 10,000 closed lanes the snapshot stops on row 10,001 and schedules a retry before any batch.

| Closed | Path | Wall ms | Requests | Unit rows | Batches | Lane lookups |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 1,000 | Local | 33.96 | 129 | 1,005 | 126 | 1,004 |
| 1,000 | Forward | 30.37 | 127 | 1,004 | 126 | 1,004 |
| 9,995 | Local | 736.74 | 1,253 | 10,000 | 1,250 | 9,999 |
| 9,995 | Forward | 564.82 | 1,251 | 9,999 | 1,250 | 9,999 |
| 10,000 | Local | 170.24 | 1 | 10,001 (failed) | 0 | 0 |
| 10,000 | Forward | 172.01 | 1 | 10,001 (failed) | 0 | 0 |

## Indexed passes with nothing to deliver

| Closed | Path | Wall ms | Source requests | Unit rows | Batches | Lane lookups |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 1,000 | Local | 5.32 | 4 | 5 | 1 | 4 |
| 1,000 | Forward | 5.72 | 2 | 4 | 1 | 4 |
| 9,995 | Local | 3.35 | 4 | 5 | 1 | 4 |
| 9,995 | Forward | 9.29 | 2 | 4 | 1 | 4 |
| 10,000 | Local | 6.01 | 4 | 5 | 1 | 4 |
| 10,000 | Forward | 5.88 | 2 | 4 | 1 | 4 |

Every pass made one selection and one batch request. None requested a snapshot, caller verification or peer work.

## Earlier M4 delivery measurements before issue 646

| Closed | Path | Wall ms | Source requests | Peer requests | Selected rows | Source units per full read |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 1,000 | Local | 132.87 | 28 | 0 | 6 | 1,005 |
| 1,000 | Forward | 207.36 | 11 | 20 | 5 | 1,004 |
| 9,995 | Local | 857.41 | 28 | 0 | 6 | 10,000 |
| 9,995 | Forward | 240.18 | 11 | 25 | 5 | 9,999 |

Each pass queried five lanes in one batch, enqueued one message and recorded the matching launch receipt. Local delivery requested two snapshots and one verification read on the source. Forwarding requested one verification read on the source and two snapshots and one verification read on the single-unit peer. Snapshot requests include any cache hits.

The test checks four and two source requests for empty passes, eleven for forwarding a result and 26 plus explicit revision requests for local delivery. Local delivery made two revision requests in these samples. A snapshot lookup can request another revision while the writer publishes its latest revision. Peer totals can vary with how much asynchronous queue processing runs before the acknowledgment reaches the source.

## Which rows decide delivery

The sole writer builds a temporary SQLite index once when it opens. This costs one pass over saved units and avoids a persistent schema change. Triggers refresh the affected unit inside transactions that change the launch, spec, phase, close time, session receipt or append a finish step. A rollback restores the prior entry. A restart reconstructs it from committed rows.

* A candidate is a runner lane in `units` with a parent. Its current `launch_id` must differ from `unit_session_state.payload.reported_launch` for that unit. A missing state or receipt qualifies. A receipt from a previous launch leaves the current launch eligible.
* Keep open candidates even before a finish step exists. Keep closed candidates with a stopped phase, saved runner failure, plain command result source, or completed `runner_steps` row for that unit, current launch and `_finish` key. This preserves the settling, failed-launch and file-backed command paths.
* For a parent qualified with another host, exclude lanes closed at or before `completion_forwarding.since` during both rebuild and maintenance. The batch query enforces the same cutoff for forwarding. Keep unqualified and same-host parents eligible for local resolution and moves.
* Resolve only the direct parent. Local reporting matches the stored parent string to an eligible owner's ID. Forwarding looks up the ID after the first colon, or the whole parent when unqualified. A local record for that ID takes precedence over any host prefix. A closed record with a case-sensitive `moved to ` prefix routes to the recorded host, which may redirect again. A closed record without that prefix rules out delivery, even with an open ancestor. A missing record leaves the lane eligible. A different host prefix then supplies the forwarding destination.
* Load all open units for owner eligibility, plus candidates and their direct parents by ID, including closed parents for move routing. Only pending IDs enter result batches. The lineage checks still exclude stop intents and moved sources.
* The batch query checks the current receipt again. It reads the latest `_finish` revision only when the launch matches, `unfinished=0` and the payload marks the result finished. The existing runner failure fallback, plain command file read, settled interruption handling and forwarding cutoff still apply.
* Local enqueue and the receipt commit together. Forwarding keeps its destination deduplication and records the source receipt after acknowledgment. Neither indexing a lane nor reading its result acknowledges it.

## Closed owners and long histories (issue 658)

On startup the writer walks the saved units once, looking up each unreported lane's direct owner by primary key. The temporary table keeps the lane ID, owner ID and eligibility. A partial index contains only eligible pairs. A second index by owner lets the triggers change eligibility for just that owner's lanes when its row appears, closes, changes move diagnostic, reopens on import or disappears. This keeps a returning owner's results available without scanning history or inventing receipts.

Run `AIRSHIP_TEST_NO_SERVICES=1 cargo test -p airship --lib closed_owners_do_not_add_work -- --nocapture </dev/null`. The fixture has one result for a live owner on a private peer. Every additional lane has a current finished step, no receipt and a closed local owner. The timer excludes fixture setup, writer restart and an independent selection check. The table shows debug measurements on an M1, with the test applied to `0d980ea9` for the baseline.

| Version | Additional lanes | Wall ms | Source requests | Selected units | Batches | Lane lookups |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Before | 0 | 141.48 | 11 | 1 | 1 | 1 |
| Before | 10,001 | 211.28 | 1 | `store_busy` | 0 | 0 |
| After | 0 | 77.83 | 11 | 1 | 1 | 1 |
| After | 10,001 | 125.77 | 11 | 1 | 1 | 1 |

Both successful post-change runs recorded the current launch receipt and queued one message across two passes. Timing varies with load. The regression compares request counts, selected rows and result lookups. An engine test also interrupts any statement reaching 10,000 SQLite instructions during selection and changes to an unrelated owner with 10,001 stale lanes present.

The forwarding measurement isolates candidate selection because change 639 already scoped caller verification by ID after the original issue 628 measurements. The baseline's local dispatch still needs the separate snapshot fix for issue 646. In a disposable build with that fix (`de70505d`) and this change, a local variant of the regression selected two units, checked one result in one batch and made 28 source requests with both zero and 10,001 additional lanes. It queued one message in each case.
