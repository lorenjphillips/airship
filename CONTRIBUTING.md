# Contributing

Read [AGENTS.md](AGENTS.md), [architecture](docs/spec/00-architecture.md) and the
[CLI contract](docs/spec/cli.md) before changing behavior. The
[design system](docs/design/system.md) governs the Mac app. Describe the user-visible
problem and expected result in an issue or pull request; report vulnerabilities through
[SECURITY.md](SECURITY.md).

Use Python 3.12+; `airship/` uses only the standard library. Tests use `unittest`.
Install tmux 3.2+ and git for integration tests. App development requires macOS 15+,
Swift 6 and the macOS SDK; full Xcode provides XCTest and universal release tooling.

From the repository root:

```sh
python3.12 -m unittest discover -s tests < /dev/null
make lint-boundary PYTHON=python3.12
make scrub PYTHON=python3.12
make e2e PYTHON=python3.12
make e2e PYTHON=python3.12
make zipapp PYTHON=python3.12
make release-artifacts PYTHON=python3.12
```

Tests bootstrap disposable HOME, AIRSHIP_HOME, runtime configuration and explicit tmux
sockets. They block native launchd/systemd/cron mutation even with a temporary HOME.
Use `init --no-scheduler` in smoke tests. Service behavior is tested with an injected
runner, never a live user service manager. Never start real agent sessions in tests.
Keep stdin closed and set a timeout on subprocesses. E2E runs retain separate logs and
receipts in `tests/e2e/out/`; `latest` points to the newest run.

Every command and flag belongs in `airship/cli/catalog.py`. Update the specification,
generated reference and relevant schemas together. Public signatures are frozen;
after an intentional change run `python3.12 -m tests.test_contract --update`, review
the signature diff and explain it in the pull request. Keep layer dependencies and
the policy-free core intact. Add regression coverage for behavior changes; avoid tests
that merely repeat implementation details.

For the app, run `swift build` and `swift test` from `app/`. Test controls and layout in
both appearances using synthetic previews. Use only design-system controls and the
shared keyboard action table. Build bundles with `--no-open` and a temporary
`AIRSHIP_APP_DEST`; do not replace an installed app or change login services during tests.
See [app/AGENTS.md](app/AGENTS.md) for preview commands and GUI-only tests.

For the iOS companion, run `python3 ios/Scripts/check.py`. It checks the Swift core with
fake networking and credentials, plus project metadata, without a simulator. Native iOS
compilation and device layout checks require the SDK listed in the
[iOS guide](docs/mobile-ios.md); the core check does not replace them.

Keep examples synthetic. Run scrub before sharing patches; use the public contributor
identity configured in `tests/scrub/identity.json` for commit metadata. Do not weaken
scrub rules to admit private information. Include the problem, resulting behavior,
validation and material limits in the pull request. Contributions are licensed under
the repository's [MIT license](LICENSE); retain third-party notices.
