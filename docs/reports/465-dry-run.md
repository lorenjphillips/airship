# 465: Dry-run snapshot missing-file failure

Label: `airship:airship-c2467a`

The full gate on `e0ca9bdb` reported `dry_run::dry_run_changes_nothing_for_every_write_command` failing with OS NotFound (code 2), without an operation or path. The other ignored cases reportedly passed. One isolated run of that regression on the unfixed revision passed; the original gate's exact disappearing entry cannot be recovered from that error.

Before changing exclusion order, an isolated regression reproduced the failure deterministically: bind a synthetic socket and write its probe record, collect directory entries, remove the socket and record, then pass the cached entries through the snapshot walker. It failed at `symlink_metadata` on the fixture run entry `sample.probe` with OS NotFound (code 2). No timing, sleeps or whole-test retries are involved.

The matching writer lifecycle is in `crates/airship-engine/src/host/probe.rs`: `Helper::open` binds a socket allocated by `Paths::helper_socket` beneath `home/run`. `Record::create` in `host/probe/session.rs` creates its `.probe` record; `Record::close` calls `forget`, which removes both paths. Cleanup can therefore occur between snapshot enumeration and metadata lookup. Database sidecar removal has the same exposure to the misplaced exclusion; the isolated regression covers a removed sidecar as well.

The fix applies the existing control database and run-entry exclusions before metadata lookup. A small entry helper lets the test exercise precisely the enumeration-to-lookup boundary. Exclusions are unchanged, and unexpected errors still fail. Filesystem errors now identify their operation and path; snapshots after a dry-run command identify the command too.

Persistent file bytes and directory entries, logical database rows and pane identities retain their existing snapshot coverage. The isolated regression verifies file content changes, deletion and errors for missing persistent entries. The ignored regression additionally injects a persistent file, a database row and a pane and verifies each is visible to the snapshot.

Validation uses `CARGO_PROFILE_TEST_DEBUG=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0`, disposable fixture homes, private sockets, closed stdin and `AIRSHIP_TEST_NO_SERVICES=1` for tests.

Validation passed:

- `cargo check -p airship`.
- `make lint` with zero violations and no baseline changes.
- `cargo clippy --workspace --all-targets -- -D warnings`.
- `cargo test -p airship --lib --bins --tests`: 425 passed, 16 ignored, zero failures.
- `cargo test -p airship --test suite dry_run::dry_run_changes_nothing_for_every_write_command -- --ignored --exact`: one passed, including the mutation controls.
- `cargo test -p airship --test suite dry_run::snapshot_skips_entries_removed_after_enumeration -- --exact`: one passed; the same test failed before the exclusion-order fix.
- `cargo fmt --all --check`, `git diff --check` and the tree scrub.

The change is limited to the dry-run test module and this report, below 1000 lines. No blockers remain.
