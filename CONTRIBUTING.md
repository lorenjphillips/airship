# Contributing

Describe the user-visible problem and expected behavior. Follow [AGENTS.md](AGENTS.md) and use the pinned Rust toolchain.
Run `make check`; keep tests fast, synthetic and independent of live services. Keep `docs/cli.md` generated with `cargo xtask docs --write`.
Use `make deploy` for a local development refresh, plus space-separated SSH destinations in `DEPLOY_HOSTS` (environment or gitignored `local.mk`).
Development deploys use `profile.fast`; shipped releases use `make release-artifacts`.
For Mac app changes follow [app/AGENTS.md](app/AGENTS.md). Preserve [MIT licensing](LICENSE) and third-party notices.
Report vulnerabilities privately through [SECURITY.md](SECURITY.md).
