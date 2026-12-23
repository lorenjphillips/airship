# Test resources

Cargo defaults to four test threads through `.cargo/config.toml`. An explicit
`RUST_TEST_THREADS` takes precedence. `make test` defaults to eight threads and
raises a numeric soft open-file limit below 4096 to 4096 in its recipe shell.
It preserves a higher or unlimited limit and fails if the requested raise is
unavailable. The calling shell is unaffected.

Four threads keep direct Cargo runs usable with the macOS shell default of 256
descriptors. Eight threads alone are insufficient: during investigation,
one of three library runs at limit 256 failed in
`unflagged_stop_spares_live_lanes_on_a_host_that_was_silent_when_checked` with
OS error 24. The other two passed. No test assertions or fixture semantics changed.

## Descriptor measurement

On an M4 Pro MacBook with Rust 1.99.1, three complete `airship` library runs at
explicit `RUST_TEST_THREADS=8` and soft limit 4096 peaked at **253, 248 and 249**
open descriptors. All three passed (323 tests each). These peaks exceed half of
256 and leave essentially no headroom at the default limit, justifying the
higher limit for `make test`.

The measurement launched the library test executable produced by
`cargo test -p airship --lib --no-run --message-format=json`, with stdin closed
and `AIRSHIP_TEST_NO_SERVICES=1`. A separate process sampled macOS
`proc_pidinfo(pid, PROC_PIDLISTFDS, ...)` every 2 ms, dividing its returned byte
count by the eight-byte `proc_fdinfo` size. Samples numbered 1066, 1096 and 1087.
This counts the library process, including inherited standard descriptors, not
its children. Sampling can miss shorter peaks; the reported values are observed
lower bounds. The final successful samples were 35, 22 and 14 descriptors.

Three additional library runs at four threads and limit 256 each peaked at
165 descriptors and passed all 323 tests.

No particular leaking fixture was established. The falling counts near exit do
not prove every fixture releases its resources, but the evidence supports
concurrent resource pressure rather than identifying a persistent leak. No
fixture cleanup change is included.

`sh scripts/test-test-settings.sh` exercises Cargo environment defaults and
explicit overrides using a disposable Rust executable. It also exercises the
actual Make test recipe with a substitute executable, checking service isolation,
thread selection, raising a 256 limit and preserving an 8192 limit. `make check`
runs this regression check.

## Validation

The complete `cargo test --workspace` run passed with the soft limit set to 256,
`RUST_TEST_THREADS` unset, `AIRSHIP_TEST_NO_SERVICES=1` and stdin closed. Tests
marked ignored remained excluded. The settings regression script, `make lint`,
workspace Clippy with warnings denied, formatting, tree scrub and diff whitespace
checks also passed.
