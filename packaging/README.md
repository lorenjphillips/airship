# Native release tooling

The workspace Cargo.toml owns the release version. All commands run from the repository root.

```
cargo xtask release version
cargo xtask release version --sync
cargo xtask release version --check v1.0.0
cargo xtask release build macos-arm64 dist
cargo xtask release build macos-x86_64 dist
cargo xtask release build macos-universal dist
cargo xtask release build linux-x86_64 dist
cargo xtask release build linux-aarch64 dist
cargo xtask release homebrew owner/repository dist dist
cargo xtask release cask owner/repository dist dist
cargo xtask release checksums dist
cargo xtask release stage macos-universal dist staged-cli
cargo xtask release plugin target/release/airship
cargo xtask release plugin --check target/release/airship
cargo xtask release brand
```

Install the Rust target triples before building. Build each operating system on its native host;
Linux cross builds additionally need the target linker and C toolchain for bundled dependencies.
The release workflow uses separate native Linux runners for each architecture. macOS universal
combines both Darwin targets with lipo. Raw executables use explicit platform names and never
use the legacy archive extension. The Homebrew formula needs all four architecture-specific
binaries. Cask rendering needs Airship-<version>.dmg. Rendering validates repository names and
requires every template placeholder to resolve.

The stage command verifies the selected executable and installer against SHA256SUMS, then
writes airship, install.sh and fresh sums into a dedicated app input directory. Set
AIRSHIP_CLI_DIST to that absolute directory when invoking app/build.sh --no-open --stage DIR.

Plugin generation invokes the native guide --format skill command with closed stdin, a
30-second deadline, disposable homes and explicit sockets through the native containment
runner. Unavailable containment fails rather than running the candidate on the host.
The checked-in skill is refreshed during native integration, before release. Brand packaging
writes deterministic stored ZIP records and the favicon from the exported PNG sizes.

The release installer source is packaging/install.sh. It selects a platform-native asset,
checks exactly one SHA256 entry, installs atomically, and calls native init with closed stdin.
Local app input directories may use the verified generic airship filename. The contained
installer regression suite is `cargo xtask release test-install`; it covers exact native
bytes and mode, duplicate/malformed/tampered checksums, HTTP refusal, and the service guard.

CI's airship-contained macOS runner label requires sandbox-exec and the existing desktop-linux
Docker context with the pinned fixture image already provisioned. Hosted runners perform
formatting, linting, unit tests and local installer checks; the contained job also runs the
Linux legs. Missing containment is a failed prerequisite. Scrub jobs retain the reference
scanner until its native replacement is implemented, including the release artifact scan.

The Phase A skill snapshot follows the native guide template and catalog without executing
the candidate. The contained plugin check validates the snapshot against guide output during
Phase B; guide must support a disposable uninitialized home without starting a service.
The self-hosted integration job runs only for trusted non-PR events; pull requests use hosted
runners. Runner provisioning and the first contained CI run remain integration prerequisites.
