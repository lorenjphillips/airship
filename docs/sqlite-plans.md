# SQLite statement reuse

For issue 666, the engine enables SQLite's query planner stability guarantee when opening a store connection. Doing this before the first query also covers migration checks before the writer applies its pragmas. Open flags, locking, durability and the schema are unchanged.

On a disposable store opened by the production writer, 20,000 cached transcript upserts over eight event IDs produced 19,999 re-preparations with stable plans disabled and zero with them enabled. The regression test checks both the execution count and the re-preparation count across cache returns.

## Partial index audit

No reader needed a parameter replaced with a literal. The other reads of these tables use independent keys, include history outside the partial index, or perform maintenance. No production query binds a LIKE or GLOB pattern. The provisional title trigger builds one pattern from the new launch ID. The bound LIKE in the session growth tests is test-only.

| Index | How readers select the indexed rows |
| --- | --- |
| title_backfill_pending | Backfill uses pending=1 and binds the cutoff. |
| invalid_root | PID verification repeats the null, type and range checks. |
| stop_evidence_null | Verification includes launches with IS NULL. |
| stop_pid_null | The PID lookup also includes launches with IS NULL. |
| unit_jobs_unfinished | Snapshot job and closing-unit reads exclude finished and cancelled literally. |
| units_active_name | Snapshots, admission, completion, step verification, policy, permissions, providers, usage and uninstall specify closed IS NULL. |
| units_closed_panes | Previous panes requires both closed and pane to be non-null. |
| units_closed_lanes | Lane lookup repeats the closed, valid JSON, lane and moved-diagnostic conditions. |
| units_fetches | The timestamp comparison implies a non-null fetch time. The closed and valid JSON conditions are explicit. |
| units_closed_branches | The cutoff comparison implies a non-null close time. Role, JSON, worktree, branch type and detach checks are literal. |
| units_aliases | Alias selection checks valid JSON and excludes the literal empty object. |
| units_closed_owner | Owner lookup binds the owner and specifies closed, valid JSON and lane. |
| units_worktree | Path lookup requires valid JSON. |
| units_project | Latest project requires valid JSON and absent worktree and runner. |
| units_cwd | Directory and workspace lookups require valid JSON. |
| units_launch_cwd | Workspace launch directory lookup requires valid JSON. |
| units_* home indexes | Each adapter reads its non-null override and, separately, a non-null HOME where that override is null. Both require valid JSON. |
| recent_projects | Project discovery specifies project IS NOT NULL. |
| deliverable_lanes (temporary) | The completion view uses the bare deliverable predicate. |
| runner_step_active_hold | Hold admission specifies released=0. |
| operations_active | The active_operations view repeats the literal phase, outcome and send exclusions. |
| version_dead | Version cleanup uses dead IS NOT NULL and binds the snapshot cutoff. |
| operations_cascade | Cascade binds the payload hash and names stop and close literally. |
| framework_job_active | Admission and recovery name intent and running literally. |
| config_publication_pending | Admission and recovery specify the literal intent phase. |

Cost tests interrupt SQLite at a virtual machine instruction budget with unrelated history present. This checks that work stays bounded even where another index can satisfy the same lookup.

## Operation and session costs for issue 660

Launch admission counts active operations across generations. Delivery counts active operations and all operations in the requested generation. Both use the same partial index through the existing view, including its exceptions for sends with an unknown delivery or a cancelled phase. The separate total for the generation limit comes from a counter initialized from existing operations. Triggers maintain it in the transaction that inserts, moves or removes an operation.

The writer installs the session schema at initialization. Stores that already seeded sessions still get one title backfill before advancing the seed marker to 2. Subsequent observation commits update the affected session and let the existing triggers schedule title work. The derived session index upgrades unversioned files in a transaction. Each open still creates the temporary owners table and cleans up expired data, using the index on dead versions to skip live history.

SQLite progress callbacks counted virtual machine instructions with stable plans enabled. Each workload used 10,001 distinct completed operation IDs, retained sessions with paths, or live versions from distinct sources, respectively. The index also had one expired version. Open costs cover SQL after connecting to an initialized index.

| Work | Before | After |
| --- | ---: | ---: |
| Launch active count | 110,035 | 10 |
| Delivery total and active counts | 160,057 | 36 |
| First observation commit with one event | 331,201 | 1,052 |
| Next commit advancing the transcript offset | 331,017 | 838 |
| Session index open | 30,412 | 354 |

For issue 670, the `sqlite-open` lint requires production file opens under `crates/` to go through `storage::open_connection`. Import `rusqlite::Connection` under its own name. Test code and calls with the literal `":memory:"` are exempt. The baseline allows zero direct opens outside the helper.

The lint reads the source without expanding macros, so it misses calls inside macros. It reports an in-memory path stored in a variable. Write the literal `":memory:"` at the call site or use `open_in_memory`. It also reports matching calls on a type named `Connection` from another crate. Such a call would need a baseline entry.

Hold admission runs with a 2,000-instruction budget both while a hold blocks dispatch and after release. With 4,096 historical holds, the second attempt must establish that no active hold remains. Dispatch succeeded within budget with the normal query. Temporarily forcing a table scan with `NOT INDEXED` caused SQLite to interrupt the test.

## Checkpoint and location costs for issue 659

Checkpoint exclusions include the service home and the default configuration directory for every configured adapter. Each adapter also contributes every saved override and each fallback derived from a saved HOME without that override. Successive index seeks skip repeated values, including launches with different unit names. The store merges only identical strings. Capture resolves each spelling independently before merging paths, since one spelling may exceed the filesystem path length limit. The exclusion set has no recency cutoff. A read exceeding the byte budget fails before capture.

The adapter indexes replace `units_env`. A previous build recreates that environment index at its next start. Rebuilding it on a stable-plan in-memory store with 10,000 units took 160,535 SQLite instructions and a median of 10.8 ms over five isolated runs. Switching back drops it again.

The writer seeds one row per working directory when installing the location table or changing the service home. Unit inserts, updates and deletes refresh the affected directories in the same transaction. Each directory records the newest unit and the newest eligible project timestamp separately. The refresh trigger tests the service home once per folder and leaves the project timestamp null there without searching the folder’s history. The project index excludes worktrees and runners. Discovery reads in timestamp and path order and checks path components against the service home until it accepts 4,000 folders. This also excludes imported spellings with repeated separators. Merging with other sources can only improve a candidate’s rank if that source also supplies the path. Transfer puts the moving unit first, then reads by descending start time, name and ID until it has 32 distinct paths.

Cleanup probes both saved directory fields for the workspace itself and its slash-delimited descendants, including the resolved workspace path. It also checks open units for links on disk. The kept-folder report in `move show` stops here. Restoring an original folder considers only other open units.

Before comparing or removing a called-off move’s workspace, background cleanup also resolves saved folders on disk if the probes and open units found no occupant. This catches closed units whose folders have since become links into the workspace. Each read takes up to 1,000 keys, first in `unit_locations` working directory order, then by successive seeks in `units_launch_cwd`, skipping launch folders already covered by working directories. The cursor advances past the last key even when the whole page overlaps. Cleanup stops on the first match or read failure and keeps the workspace in either case. There is no total folder limit.

SQLite progress callbacks counted instructions on a stable-plan store with one open unit and 10,001 closed units with distinct names, environments, working directories and launch directories. Each old read reached the row limit and returned `StoreBusy`. The transfer measurement includes the moving unit in the new read. The old read failed before the separate unit lookup. The cleanup row measures the fast check for a missing directory. In the additional background check, a full working directory page took 5,013 instructions and a full page of launch keys took at most 44,014, excluding filesystem work.

| Read | Before | After |
| --- | ---: | ---: |
| Checkpoint, three adapters | 790,135 | 378 |
| Project candidates | 910,211 | 20,019 |
| Transfer folders | 790,135 | 109 |
| Workspace occupancy, fast check | 1,280,238 | 78 |
