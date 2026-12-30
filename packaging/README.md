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
Build each Linux architecture locally. macOS universal combines both Darwin targets with lipo. Raw executables use explicit platform names and never
use the legacy archive extension. The Homebrew formula needs all four architecture-specific
binaries. Cask rendering needs Airship-<version>.dmg. Rendering validates repository names and
requires every template placeholder to resolve.

The stage command verifies the executable, installer and LICENSES-<platform>.txt against SHA256SUMS,
then writes airship, install.sh, LICENSES.txt and fresh sums into a dedicated app input directory. Set
AIRSHIP_CLI_DIST to that absolute directory when invoking app/build.sh --no-open --stage DIR.

Plugin generation reads the candidate's offline command catalog with closed stdin and a disposable home.
It renders the agent-safe commands without an engine dependency or running service. Brand packaging
writes deterministic stored ZIP records and the favicon from the exported PNG sizes.

The release installer source is packaging/install.sh. It selects a platform-native asset,
checks exactly one SHA256 entry, installs atomically, and calls native init with closed stdin.
Local app input directories may use the verified generic airship filename. Run `make check` before
building release artifacts and `cargo xtask scrub --paths dist/` before publication.
