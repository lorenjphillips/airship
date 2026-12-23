#!/bin/sh
set -eu

D=$(mktemp -d)
trap 'rm -rf "${D:?}"' EXIT HUP INT TERM
mkdir "$D/src"
cat > "$D/Cargo.toml" <<'TOML'
[package]
name = "test-settings-probe"
version = "0.0.0"
edition = "2024"
[workspace]
TOML
cat > "$D/src/main.rs" <<'RS'
fn main() {
    assert_eq!(std::env::var("RUST_TEST_THREADS").ok(), std::env::args().nth(1));
}
RS
env -u RUST_TEST_THREADS cargo run --quiet --manifest-path "$D/Cargo.toml" -- 4
RUST_TEST_THREADS=3 cargo run --quiet --manifest-path "$D/Cargo.toml" -- 3
cat > "$D/cargo-probe" <<'PROBE'
#!/bin/sh
set -eu
test "$AIRSHIP_TEST_NO_SERVICES" = 1
test "$RUST_TEST_THREADS" = "$EXPECTED_THREADS"
limit=$(ulimit -Sn)
case "$limit" in
    unlimited) ;;
    *) test "$limit" -ge "$EXPECTED_LIMIT" ;;
esac
PROBE
chmod +x "$D/cargo-probe"
(
    ulimit -Sn 256
    env -u RUST_TEST_THREADS EXPECTED_THREADS=8 EXPECTED_LIMIT=4096 make test CARGO="$D/cargo-probe"
)
(
    ulimit -Sn 8192
    RUST_TEST_THREADS=3 EXPECTED_THREADS=3 EXPECTED_LIMIT=8192 make test CARGO="$D/cargo-probe"
)
