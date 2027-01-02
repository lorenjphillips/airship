# Delivery regression coverage

M08 exercises the regular delivery poll with controlled wall time and paused Tokio time. It checks that the queue stays pending at 59 seconds, reports a public fault and stores `delivery_stalled` at 60 seconds, then records one native receipt and clears the fault. The poll uses one timestamp for both the age comparison and the public waiting reason. A separate process test keeps a partial native transcript open until the service reports it incomplete and verifies delivery after the record is readable. The slow gate includes `live_state`, and both stall regressions run in the regular gate.

M09 drives 15 delivery ticks over 3.5 virtual seconds. The counted terminal observes four gate checks and no submission while the dialog is open. Publishing the closed dialog releases the pending message once. The slow gate runs the process test, which answers the dialog in the synthetic runtime and checks for one terminal paste and one received message.

M10 samples three acknowledged service ticks during compaction and checks that the message remains pending and the native turn receives no queued input. The lost-hook case publishes the native compaction boundary without emitting `SessionStart`. Both cases advance the runtime one step and verify one delivery in the original session and turn.

## Measurements

Test harness elapsed times on an M4 Mac mini, excluding compilation. Each number is from one sequential run except the updated dialog process check, which is the median of three runs. The baseline was `bd4f262d`, with its ignored stall explicitly selected.

| Case | Baseline | Updated |
| --- | ---: | ---: |
| M08 stall and recovery | 66.07 s | 0.46 s controlled, 4.12 s process check |
| M09 dialog retry and delivery | 10.69 s | 0.44 s controlled, 5.50 s process check |
| M10 compaction with completion hook | 6.66 s | 3.19 s |
| M10 compaction without completion hook | 7.55 s | 3.16 s |
| Total | 90.97 s | 16.87 s |

## Verification

Formatting, lint, Airship Clippy, and the focused delivery, mid-turn, and compaction tests passed. Checks used `CARGO_BUILD_JOBS=2`, `AIRSHIP_TEST_NO_SERVICES=1`, and closed stdin.

The ignored dialog process check passed. The grouped ignored run passed all 12 suite cases and two soak cases. The idle soak failed there and on an isolated retry with `launch_ownership_changing` after starting a synthetic lane. The baseline passed three isolated runs, and the final patch passed an isolated rerun.

## Background delivery (issues 665 and 669)

The work list starts with open, live units and checks their attempts, queues and answered decisions. The background loop caches the resulting IDs until the writer's total change count advances. Launch receipts and recovery both update the unit row, so the next pass can pick up retained work even after an empty result. Receipt reconciliation still uses the separate pending-attempt list because stopped units can have receipts to reconcile.

The writer publishes a separate work count for the background loop. Its SQLite update hook tracks the tables below. The pending-attempt view reads both attempts and queues. Arming a job can make an existing message eligible for delivery.

| Work | Tables |
| --- | --- |
| Units and launches | `units`, `unit_jobs`, `unit_reservations`, `unit_launches`, `unit_launch_specs`, `launch_roots`, `unit_stop_evidence`, `unit_fresh_launches` |
| Session and input readiness | `unit_session_state`, `unit_session_bindings`, `unit_conversation_facts`, `unit_conversation_generations`, `runtime_observations` |
| Delivery and answers | `delivery_queues`, `delivery_attempts`, `delivery_jobs`, `decisions` |
| Moves | `move_records`, `move_steps`, `move_unit_leases`, `move_reservations` |
| Tags and notices | `controller_tag_intents`, `permission_notifications` |
| Runner progress and completion | `runner_steps`, `runner_step_holds` |

The hook counts insertions and deletions of runtime observations. For updates to an existing observation, the writer compares the old and new session and input state at commit. A change in activity, turn, dialog, draft or source availability can wake delivery. Transcript progress and usage alone leave the count unchanged. Maintenance, unrelated client writes and retained session bookkeeping also leave it unchanged. The move, active move, delivery, tag and notice caches still use the total count of all writes. A missed wake can delay a check by at most the ordinary four-tick idle interval.

The loop marks the work count seen before each pass. A change during the pass or before the wait remains visible. The one-tick floor and four-tick idle ceiling both start when the pass finishes. Bursts coalesce into one pass at the floor. A launch receipt for a stopped unit or a newly closed dialog releases queued input within one tick in the paused-clock tests. The default tick is 250 ms. Stop interrupts the wait. A maintenance owner stops at 30 seconds even with a 60-second tick if maintenance is still active. Clearing maintenance after a failed uninstall restores normal passes.

A store refusal starts its full backoff at the end of the pass, including any health work. A delivery hold retries after one second. If it comes due during another attempt, the next pass runs at the tick floor. Each attempt clears its old hold and records a fresh one if still blocked. A completion blocked by a manual health check stays pending for the next ordinary pass. Move checks, health checks and future completion deadlines can shorten the idle wait.

### Measured background passes

Each case counted pass starts in the first ten seconds of paused Tokio time at the default tick. The working unit received 24 transcript and usage updates in groups of four, 250 ms apart within each pass. Those updates took 750 ms per pass before the idle wait began. The busy unit had one queued message and no further writes.

| State | Passes in 10 s | Passes per second |
| --- | ---: | ---: |
| No open unit, one closed queue | 10 | 1 |
| Working unit, empty queue, unrelated writes during each pass | 6 | 0.6 |
| Busy unit, one queued message | 10 | 1 |

Only the first pass with the closed queue requested delivery work. With a 400 ms tick and no writes, a dialog prompted checks at 0.4, 1.4, 2.4 and 3.4 seconds. With the default tick and 50 ms of work before the first check, the checks ran at 0.3, 1.3, 2.3 and 3.3 seconds. Each pass made one attempt. When the pane disappeared at the fourth check, the next pass returned to the idle interval.

With a live unit blocked by a dialog, eight direct delivery checks 250 ms apart made one work list request and four queue reads for the live unit. Counts were identical with zero and 300 closed queues holding 16 KiB messages.

The engine test uses two live units and 500 closed units. Each closed unit has an 8 KiB queued message and an undelivered answer. The work list query returned only the live unit with pending work in fewer than 1,000 SQLite virtual machine instructions.
