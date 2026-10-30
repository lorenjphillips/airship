# Terminal submit and mode verification

Run from the repository root with Python 3.12+:

```sh
PYTHONDONTWRITEBYTECODE=1 python3.12 -m unittest tests.unit.test_terminal_return
python3.12 app/Tests/test_dialogs.py
python3.12 app/Tests/test_shortcuts.py
python3.12 app/Tests/test_composer_commands.py
PYTHONDONTWRITEBYTECODE=1 python3.12 app/Tests/test_menu.py
```

The raw probe uses a client PTY attached to an explicit temporary socket, production
`server._configure`, bundled terminfo compiled into a temporary directory, and a raw-mode
inner logger. It sends bytes through the client PTY, rather than tmux `send-keys`.
Every program and session is synthetic. Cleanup terminates only its client and named
session. The Swift harness uses the pinned Ghostty engine and an in-memory backend in
an unshown window; it never attaches to a runtime or uses the clipboard.

## Byte evidence

With tmux 3.7c, the production configuration (extended keys default off) produced:

| Client input | Inner program receives (hex) |
|---|---|
| Return, `0d` | `0d` |
| Short CSI-u Return, `ESC [ 13 u` | `1b5b313375` (unchanged) |
| Explicit CSI-u Return, `ESC [ 13 ; 1 u` | `0d` |
| Kitty keypad Enter, `ESC [ 57414 u` | `1b5b353734313475` (unchanged) |
| Kitty Return press, `ESC [ 13 ; 1 : 1 u` | `1b5b31333b313a3175` (unchanged) |
| Kitty Return release, `ESC [ 13 ; 1 : 3 u` | `1b5b31333b313a3375` (unchanged) |
| modifyOtherKeys Return, `ESC [ 27 ; 1 ; 13 ~` | `0d` |
| Shift Return, `ESC [ 13 ; 2 u` | `0d` |
| Explicit newline binding, `ESC CR` | `1b0d` |

The probe repeats these with inner kitty flag requests 1 and 31, modifyOtherKeys mode 2,
and tmux `extended-keys` off/on/always. CR, explicit CSI-u Return and modifyOtherKeys
Return become `0d` throughout. Kitty requests alone do not change the table. With
extended keys always, Shift Return becomes `ESC [ 27 ; 2 ; 13 ~`. With extended keys
on/always and an inner modifyOtherKeys request, tmux also re-encodes Alt combinations;
for example ESC-CR becomes `ESC [ 27 ; 3 ; 13 ~`. The probe prints every result.

Before the app submit bindings, the pinned Ghostty engine produced CR for ordinary
Return in legacy/kitty flag 1/modifyOtherKeys modes, but `ESC [ 13 u` with kitty flags 31.
Keypad Enter produced `ESC [ 57414 u` with either kitty flag request. The production
bindings now produce one CR for both keys in all four modes, no bytes on release,
and ESC-CR for both shifted keys. Other input continues through Ghostty.

This reproduces an encoding compatibility hazard, not the cause of a particular
unsent prompt. Plain Return already reaches the raw program correctly. The probe
neither proves which flags were active during an incident nor exercises a live
Claude Code parser. Current [Claude Code terminal documentation](https://code.claude.com/docs/en/terminal-config)
says Enter submits, Ctrl+J inserts a newline, and extended tmux keys distinguish
Shift+Enter. Its [changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md)
records kitty/numpad handling fixes; behavior depends on the runtime version and
custom keybindings. No runtime preferences are inspected or changed by these tests.

## Mode state coverage

`SessionDraftHarness` exercises draft-first creation, Start in Terminal without sending,
repeated mode shortcuts, preserved Chat text, per-unit mode restoration, and fresh
session editability until submission. The CLI fake records all mutations.

`DialogHarness` suspends a dialog read, enters Terminal before the workspace task runs,
and completes the old read. Entering Terminal must close Chat synchronously, reject
that completion, preserve the draft and prevent another Chat read. `ChatSession.open`
also guards Terminal mode so a first-send completion cannot restart an invisible follower.

Toolbar, shortcut, recovery links, interactive command dispatch and per-unit mode
restoration all write the same `terminalModes` map; its transition observer closes Chat
for the selected unit. Mode changes do not submit, clear, or copy the TUI's pending
input. That input stays in the running pane; Chat's separate draft stays in the app.
