# Contributing

Describe the user-visible problem and expected behavior. Follow [AGENTS.md](AGENTS.md) and use the pinned Rust toolchain.
Run `make check`; keep tests fast, synthetic and independent of live services. Keep `docs/cli.md` generated with `cargo xtask docs --write`.
Use `make deploy` for a local development refresh, plus space-separated SSH destinations in `DEPLOY_HOSTS` (environment or gitignored `local.mk`).
Development deploys use `profile.fast`; shipped releases use `make release-artifacts`.
For Mac app changes follow [app/AGENTS.md](app/AGENTS.md). Preserve [MIT licensing](LICENSE) and third-party notices.
Run `make app` for an incremental debug build of Airship Dev using your installed CLI, or `make app-mock` for synthetic fixtures; keep `app/.build` for runtime resources.
Set `AIRSHIP_APP_DEST` to change the destination (default `~/Applications`), `OPEN=0` to skip launching, or `AIRSHIP_DEV_SIGN_ID` to choose a signing identity.
Report vulnerabilities privately through [SECURITY.md](SECURITY.md).
