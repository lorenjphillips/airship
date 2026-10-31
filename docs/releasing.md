# Releasing Airship

The version source is the root `Cargo.toml`. `cargo xtask release version` checks the tag and derived metadata. Release builds use the pinned Rust toolchain and full Xcode with macOS SDK 26+
and Swift 6.2+. `app/build.sh` requires this toolchain for staging and installation
so native macOS 26 chrome is included; the deployment minimum remains macOS 15.
Select Xcode with `DEVELOPER_DIR` when needed. Plain `swift build` still supports
older SDKs for compatibility checks. Staged bundles record the SDK in `DTSDKName`.
The CLI is a native executable and requires no Python interpreter. The Mac app pins its Swift dependencies
in `app/Package.swift` and `app/Package.resolved`.

## Prepare and validate

Set the version, then synchronize and review derived metadata:

```sh
make sync-version
make check-version TAG="v$(cargo xtask release version)"
AIRSHIP_TEST_NO_SERVICES=1 cargo test --workspace --locked < /dev/null
make lint-boundary
make scrub
make e2e
make e2e
make release-artifacts
```

The tag must match the version printed by `cargo xtask release version`. Update CHANGELOG.md and test the Mac
app in light and dark. Review the E2E receipts and manual checks in
[the testing spec](spec/testing.md#9-manual-live-checks). Keep test homes and sockets
disposable, pass `--no-scheduler`, and never start real services or agent sessions in
automated checks. Review public signature changes before regenerating the contract.

`make release-artifacts` writes the selected platform executable in `dist/`, `dist/install.sh` and
`dist/SHA256SUMS`, then scrubs them. The installer verifies the native executable checksum. Install smoke tests use `--no-init` with a throwaway HOME.
Release compilation remaps the workspace, home and Cargo home paths to stable paths under
`/build`, including dependency diagnostic locations, while retaining compiler flags from the environment.

## Configure signing and notarization

Add these **repository Actions secrets** in GitHub Settings → Secrets and variables →
Actions. All six are required for tagged releases; workflow dispatch is always unsigned.

| Secret | Value |
|---|---|
| `MACOS_CERT_P12_BASE64` | Base64 of a Developer ID Application certificate **and its private key**, exported as `.p12`. |
| `MACOS_CERT_PASSWORD` | Password used to encrypt that `.p12`. |
| `MACOS_SIGN_IDENTITY` | Exact Developer ID Application identity, including team id, or its SHA-1 fingerprint from `security find-identity -v -p codesigning`. |
| `NOTARY_KEY_ID` | App Store Connect team API key id. |
| `NOTARY_ISSUER_ID` | Issuer UUID for that team API key. |
| `NOTARY_KEY_P8_BASE64` | Base64 of the downloaded `.p8` private key. |

For the certificate, an Apple Developer Program Account Holder creates a
**Developer ID Application** certificate in Certificates, Identifiers & Profiles using
a CSR made on a trusted Mac. Download and install the `.cer` on that same Mac so it
has the matching private key. Developer ID Installer is for installer packages and
is not the app signing identity. Follow
[Apple's Developer ID instructions](https://developer.apple.com/help/account/certificates/create-developer-id-certificates/).

In Keychain Access → My Certificates, expand that identity and confirm its private
key is present. Export the certificate and private key as an encrypted `.p12`; a
certificate alone cannot sign. Store the export password separately. See
[Apple's keychain export guide](https://support.apple.com/guide/keychain-access/import-and-export-keychain-items-kyca35961/mac).

For notarization, request API access if necessary in App Store Connect → Users and
Access → Integrations → App Store Connect API. An authorized team administrator
generates a **team key** with a role permitted to notarize (Developer or higher),
records its Key ID and Issuer ID, and downloads the `.p8` once. Individual API keys
do not support notarytool. Keep an encrypted backup; revoke and replace a lost key.
See [Apple's API key guide](https://developer.apple.com/documentation/AppStoreConnectAPI/creating-api-keys-for-app-store-connect-api).

Encode files without line wrapping (`base64 < identity.p12 | tr -d '\n'` and the same
for `AuthKey.p8`) and enter the results as secrets. Do not put keys, passwords or
exports in the repository or build logs. The workflow imports the `.p12` into a
temporary keychain, signs inside-out with hardened runtime, submits with notarytool,
staples tickets to the app and DMG, and deletes the temporary signing keychain even
on failure. Scripts are in `app/dist/`; `verify.sh` checks signatures, stapling,
architectures, assets and bundled CLI checksums. The DMG assessment uses the disk-image
`spctl -t open --context context:primary-signature` form described by
[Apple Developer Technical Support](https://developer.apple.com/forums/thread/125145).

## Build a draft release

First run the Release workflow manually with `dry_run: true`. It runs CI, builds the
CLI, stages a universal app with the **same** native universal executable, and uploads an ad-hoc signed
`Airship-unsigned.dmg` as a workflow artifact. It never creates a release or uses
signing secrets to publish. The separate App packaging workflow also tests this path
on changes to distribution inputs.

For a local unsigned packaging check:

```sh
make release-artifacts
app_dest=$(mktemp -d)
AIRSHIP_APP_DEST="$app_dest" AIRSHIP_CLI_DIST="$PWD/dist" app/build.sh --no-open --stage "$app_dest"
app/Tests/check.sh harnesses
app/dist/sign.sh --unsigned "$app_dest/Airship.app"
app/dist/dmg.sh --unsigned --out dist "$app_dest/Airship.app"
app/dist/verify.sh --unsigned dist/Airship-unsigned.dmg
```

The distribution check launches a relocated mock app with build-directory access
denied and verifies that icon, terminal and terminfo assets resolve inside the app.
`build.sh` adapts SwiftPM's generated resource accessors at compilation so bundled
assets load from the signed `Contents/Resources` directory. It uses two compiler
jobs by default; set `AIRSHIP_BUILD_JOBS` to override that limit.

A native local build verifies the current architecture; CI sets
`AIRSHIP_ARCHS="arm64 x86_64"` and verifies both slices. `app/build.sh` builds each
architecture with SwiftPM's native driver in a separate `.build/dist/<arch>` scratch
directory, then combines the executables with `lipo` before signing. A single
architecture setting also cross-compiles that requested slice. This check does not install
or open the app, register login helpers or touch an existing tmux server.

Once the reviewed change is merged, a maintainer creates and pushes the matching
`v<version>` tag using the repository's public contributor identity. The Release
workflow runs CI, checks the tag with `make check-version TAG=…`, builds the CLI
release artifacts, signs/notarizes the universal DMG and creates a **draft** release.
Its assets are:

- native platform executables, `install.sh` and `SHA256SUMS` covering every release asset.
- `Airship-<version>.dmg`, Developer ID signed, notarized and stapled.
- `agentairship.rb` (CLI formula) and `airship.rb` (Mac app cask), rendered from
  `packaging/homebrew/*.rb.in` with the release URLs and hashes.

The workflow token needs `contents: write` only in the publish job. No separate PAT
is required. Missing signing secrets fail the tagged build; there is no unsigned
fallback. A rerun may replace draft assets, but refuses to overwrite a published
release. Keep tags and published release assets immutable; ship a new version to fix
them. Review the draft's notes and hashes, test the downloaded DMG on a clean Mac,
then publish the draft in GitHub Releases. Watch the first signed run through Apple's
notarization and Gatekeeper checks; an unsigned dry run cannot validate credentials.

Copy the rendered formula and cask to the maintained Homebrew tap when available.
Until then users can install the downloaded release cask by local file path. Never
advertise a tap command before the tap exists. Published non-prerelease assets are
what `releases/latest/download` serves to the installer.

## Website ownership

The marketing website and its hosting configuration are maintained in a separate
private project. Do not add or deploy website source from this product repository.
Product release workflows do not deploy Cloudflare resources.

Keep `https://airship.party/install.sh` pointing to the latest published installer,
and keep the release/download links compatible. Publish a release before advertising
its installer or DMG. Coordinate website changes with its separate owner.
