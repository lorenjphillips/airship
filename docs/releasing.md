# Local releases

Use the pinned Rust toolchain. Set the workspace version in `Cargo.toml`, update `CHANGELOG.md`, then run:

```sh
make sync-version
make check-version TAG="v$(cargo xtask release version)"
make check
make release-artifacts PLATFORM=macos-arm64
```

Choose the supported platform for each build: `macos-arm64`, `macos-x86_64`, `macos-universal`, `linux-x86_64` or `linux-aarch64`. `cargo xtask release build PLATFORM OUT` writes the executable, installer, `LICENSES-<platform>.txt` and `SHA256SUMS`. Publish the checksummed notices alongside each executable.

For a Mac bundle, use Swift 6.2+ and macOS SDK 26+, with a temporary staging directory:

```sh
app_dest=$(mktemp -d)
cargo xtask release stage macos-arm64 dist dist/app-cli
AIRSHIP_ARCHS=arm64 AIRSHIP_CLI_DIST="$PWD/dist/app-cli" app/build.sh --no-open --stage "$app_dest"
```

Use `app/dist/sign.sh`, `app/dist/dmg.sh` and `app/dist/verify.sh` locally to sign, package and verify the staged bundle. Keep signing credentials outside the repository. Public DMGs must be Developer ID signed and notarized; ad-hoc bundles are development artifacts.

For a universal bundle, build and stage `macos-universal` and set `AIRSHIP_ARCHS="arm64 x86_64"`.
`AIRSHIP_CLI_DIST` must contain the staged `airship`, `install.sh`, `LICENSES.txt` and `SHA256SUMS` files. Signing refreshes the checksums inside the app.
`--stage` gives the stripped executables temporary ad-hoc signatures for local checks.
Archive the matching `Airship.app.dSYM` and `Airship.app.cli-symbols` beside the staged app
for crash analysis. The latter is the original CLI executable with its local symbols.
Keep both outside the DMG. Use `--icon` to regenerate the app icon before building.
Bundle metadata can be set with `AIRSHIP_APP_NAME`, `AIRSHIP_BUNDLE_ID`, `AIRSHIP_VERSION`
and `AIRSHIP_BUILD_NUMBER`.

Signing uses `MACOS_SIGN_IDENTITY`. A temporary keychain can be populated with
`MACOS_CERT_P12_BASE64` and `MACOS_CERT_PASSWORD`; `AIRSHIP_KEYCHAIN` selects its path.
Notarization uses `NOTARY_KEY_ID`, `NOTARY_ISSUER_ID` and `NOTARY_KEY_P8_BASE64`.
Run `app/dist/sign.sh --cleanup` to remove the temporary keychain after packaging.

After reviewing the artifacts, create the matching `v<version>` tag and publish the release manually. Attach the CLI artifacts and verified DMG. Keep installer and release download links stable. `cargo xtask release homebrew` and `cask` generate formula metadata from staged artifacts.
