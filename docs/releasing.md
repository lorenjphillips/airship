# Releasing Airship

The version source is `airship/__init__.py`. `packaging/version.py` checks the tag and
derived metadata. Release builds use Python 3.12 and a macOS 15 runner with full Xcode.
The CLI has no third-party Python dependencies. The Mac app pins its Swift dependencies
in `app/Package.swift` and `app/Package.resolved`.

## Prepare and validate

Set the version, then synchronize and review derived metadata:

```sh
make sync-version PYTHON=python3.12
make check-version TAG="v$(python3.12 packaging/version.py)" PYTHON=python3.12
python3.12 -m unittest discover -s tests < /dev/null
make lint-boundary PYTHON=python3.12
make scrub PYTHON=python3.12
make e2e PYTHON=python3.12
make e2e PYTHON=python3.12
make release-artifacts PYTHON=python3.12
```

The tag must match the version printed by `packaging/version.py`. Update CHANGELOG.md and test the Mac
app in light and dark. Review the E2E receipts and manual checks in
[the testing spec](spec/testing.md#9-manual-live-checks). Keep test homes and sockets
disposable, pass `--no-scheduler`, and never start real services or agent sessions in
automated checks. Review public signature changes before regenerating the contract.

`make release-artifacts` writes `dist/airship.pyz`, `dist/install.sh` and
`dist/SHA256SUMS`, then scrubs them. The installer verifies the zipapp checksum and
pins the Python interpreter. Install smoke tests use `--no-init` with a throwaway HOME.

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
CLI, stages a universal app with the **same** zipapp, and uploads an ad-hoc signed
`Airship-unsigned.dmg` as a workflow artifact. It never creates a release or uses
signing secrets to publish. The separate App packaging workflow also tests this path
on changes to distribution inputs.

For a local unsigned packaging check:

```sh
make release-artifacts PYTHON=python3.12
app_dest=$(mktemp -d)
AIRSHIP_APP_DEST="$app_dest" AIRSHIP_CLI_DIST="$PWD/dist" app/build.sh --no-open --stage "$app_dest"
app/dist/sign.sh --unsigned "$app_dest/Airship.app"
app/dist/dmg.sh --unsigned --out dist "$app_dest/Airship.app"
app/dist/verify.sh --unsigned dist/Airship-unsigned.dmg
```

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

- `airship.pyz`, `install.sh` and `SHA256SUMS` covering every release asset.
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

## Deploy the website

`site/` is a Cloudflare Worker with static assets, configured by
`site/wrangler.jsonc`; it serves `airship.party` and `www.airship.party`. The installer
is a redirect in `site/_redirects` to the latest published GitHub release. Publish the
release before advertising the installer or DMG. No app or CLI build is needed to
deploy the static page.

With Node.js and Wrangler available, authenticate to the Cloudflare account that owns
the domain, then deploy from `site/`:

```sh
cd site
npx wrangler login
npx wrangler deploy --dry-run
npx wrangler deploy
```

For noninteractive deployment set `CLOUDFLARE_ACCOUNT_ID` and
`CLOUDFLARE_API_TOKEN` in the deployment environment. Create an account-scoped token
with Workers Scripts edit permission and the zone permissions needed to manage the
configured custom domains; use Cloudflare's Workers deployment token template and
restrict it to the account/domain. Find the account id in the Cloudflare dashboard.
Never store the token in `wrangler.jsonc`. See
[Cloudflare's deployment authentication guide](https://developers.cloudflare.com/workers/ci-cd/external-cicd/github-actions/).

After deployment, check both hostnames, light/dark presentation, favicon, release
links and the `/install.sh` HTTPS redirect. Site deployment is currently manual;
the GitHub release workflow does not deploy Cloudflare resources.
