# airship Claude Code plugin

Install this repository as a plugin marketplace and select `airship`. The plugin supplies the
airship skill and a bin shim for the installed CLI. Run `airship init` first; the shim honors
`AIRSHIP_HOME`. It never edits global runtime settings or talks to tmux or ssh directly.

The skill is generated from the same catalog and guide template as `airship guide --format skill`.
Refresh it with `python3.12 -c 'from airship.cli.guide import _write_plugin_skill; _write_plugin_skill()'`.
