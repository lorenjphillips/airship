# Local releases

Use the pinned Rust toolchain. Set the workspace version in `Cargo.toml`, update `CHANGELOG.md`, then run:

```sh
make sync-version
make check-version TAG="v$(cargo xtask release version)"
make check
make release-artifacts PLATFORM=macos-arm64
```

Choose the supported platform for each build: `macos-arm64`, `macos-x86_64`, `macos-universal`, `linux-x86_64` or `linux-aarch64`. `cargo xtask release build PLATFORM OUT` writes the executable, installer and `SHA256SUMS`; preserve these release filenames and checksum verification.

For a Mac bundle, use Swift 6.2+ and macOS SDK 26+, with a temporary staging directory:

```sh
app_dest=$(mktemp -d)
AIRSHIP_APP_DEST="$app_dest" AIRSHIP_CLI_DIST="$PWD/dist" app/build.sh --no-open --stage "$app_dest"
```

Use `app/dist/sign.sh`, `app/dist/dmg.sh` and `app/dist/verify.sh` locally to sign, package and verify the staged bundle. Keep signing credentials outside the repository. Public DMGs must be Developer ID signed and notarized; ad-hoc bundles are development artifacts.

After reviewing the artifacts, create the matching `v<version>` tag and publish the release manually. Attach the CLI artifacts and verified DMG. Keep installer and release download links stable. `cargo xtask release homebrew` and `cask` generate formula metadata from staged artifacts.
