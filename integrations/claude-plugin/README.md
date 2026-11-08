# airship Claude Code plugin

Install this repository as a plugin marketplace and select `airship`. The plugin supplies the
airship skill and a bin shim for the installed native CLI. Run `airship init` first; the shim
honors `AIRSHIP_HOME` and never edits global runtime settings or talks to tmux or ssh directly.

Generate the skill with `cargo xtask release plugin target/release/airship`, which invokes
offline `airship commands --all --json` with a disposable home. Check drift with
`cargo xtask release plugin --check target/release/airship`.
