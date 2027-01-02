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

A stopped unit can keep queued messages. When a launch receipt makes the unit live during an idle wait, the loop checks delivery within one tick (250 ms by default). The loop marks the writer revision seen before each pass. The watch channel retains any later change, including one between the final check and the wait. A burst can advance the next pass only as far as the tick floor. Store refusals keep their full backoff even if the writer changes. Stop interrupts either wait.

With one pending message on a closed unit, the loop ran 10 passes in the first 10 paused seconds both before and after issue 669. Only the first pass requested delivery work. The four-tick idle ceiling remains one second by default. A held dialog schedules a retry after one second. With a 400 ms tick and no further writes, the first three passes ran at 0.4, 1.4 and 2.4 seconds.

With a live unit blocked by a dialog, eight direct delivery checks 250 ms apart made one work list request and four queue reads for the live unit. Counts were identical with zero and 300 closed queues holding 16 KiB messages.

The engine test uses two live units and 500 closed units. Each closed unit has an 8 KiB queued message and an undelivered answer. The work list query returned only the live unit with pending work in fewer than 1,000 SQLite virtual machine instructions.
