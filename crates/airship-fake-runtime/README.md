# Synthetic runtime

`airship-fake-runtime` is a development fixture. It refuses execution unless
`AIRSHIP_TEST_NO_SERVICES=1`; run executable tests through `xtask::safety::Fixture`.
It makes no network calls and discovers no runtime configuration or credentials.
Its only implicit configuration lookup is the launch's explicit `--settings` file.

Pass `--scenario PATH` alongside native launch arguments. Claude session/resume,
settings, permission, model and effort flags and Codex TUI/exec/resume flags are
accepted. Uninterpreted native arguments remain in the receipt. A supplied session
ID must match the scenario; Codex fresh-session identity comes from the scenario.

A scenario is strict JSON:

```json
{
  "fixture_root": "/fixture",
  "runtime": "claude",
  "session_id": "fixture-session",
  "receipt": "receipt.json",
  "transcript": ".claude/projects/fixture/fixture-session.jsonl",
  "clock": ["2026-01-01T00:00:00.000Z", "2026-01-01T00:00:01.000Z"],
  "deadline_ms": 3000,
  "steps": [
    {"action": "screen", "screen": {"kind": "ready"}},
    {"action": "input"},
    {"action": "assistant", "text": "Synthetic reply"}
  ]
}
```

`fixture_root` must already exist and `HOME` must resolve to its `home` directory.
Receipt paths are relative to the root; transcript paths are relative to that home.
Parent traversal and existing symlink escapes are refused. The inherited runner
boundary remains mandatory for concurrent path replacement and arbitrary hooks.
Receipts contain argv including argv[0], the complete environment, cwd, PID and
session/resume identity. `argv_bytes` and `env_bytes` preserve non-UTF-8 Unix bytes;
the corresponding text fields use lossy UTF-8 for convenient assertions. Keep
fixture environments synthetic because receipts deliberately retain all values.
`AIRSHIP_LAUNCH` is retained exactly and never generated or rewritten here.

Each transcript record consumes the next injected timestamp. Clock exhaustion is
an error. Claude user/assistant messages have session IDs, stable sequential UUIDs
and text blocks. Codex emits `session_meta`, canonical `response_item` messages
and `event_msg` task start/completion records. `fake_sequence` is fixture metadata
for deterministic message numbering across resume. Resume appends to the existing
file, continuing message IDs and consuming the clock after existing records.
`input` consumes one UTF-8 stdin line, preserving its content and whitespace except
its LF or CRLF terminator. Exhausted stdin is an error.

Available steps:

| Action | Fields and behavior |
| --- | --- |
| `screen` | `screen.kind`: `ready`, `busy`, `login_required`, or `dialog` with `text` and `options`. Clears the screen before rendering. Dialogs include a stable fingerprint. |
| `input` | Read and append one user message; Codex starts a turn. |
| `assistant` | `text`: append one assistant message; Codex completes a turn. |
| `hook` | `event`: `SessionStart`, `UserPromptSubmit`, `Stop`, or `SessionEnd`. Explicit scheduling allows crash-seam scenarios. |
| `crash` | `code`: exit at this zero-based position in the steps array, executing no later steps or automatic hooks. |
| `hang` | Stop advancing until killed or the fixture deadline expires. |
| `partial` | `text`, `bytes`: append exactly this many bytes of an assistant record, without a newline; length must be smaller than the complete record. |
| `rotate` | Rename the transcript to the same stem with `.jsonl.rotated`, then create an empty transcript. |
| `truncate` | Empty the current transcript in place. |
| `sleep` | `ms`: pause before the next step. |
| `exit` | `code`, `delay_ms`: delay, then exit without executing later steps. |
| `ignore_sigterm` | `ms`: ignore SIGTERM received during this monotonic window; later SIGTERM exits 143. |

The default fixture deadline is 30 seconds; accepted deadlines are 1–60000 ms.
Expiration exits 124, including a scripted hang or blocked stdin. There is no
implicit lifecycle hook on exit: scenarios place hooks exactly at their seam.

`hooks` optionally maps each event name to an absolute executable argv array.
Otherwise `--settings` uses native Claude `hooks.EVENT[].hooks[]` command entries
through `/bin/sh -c`. Commands inherit the fixture environment with NO_SERVICES
retained and receive native JSON on stdin. Empty, failing or malformed hook output
is inert. Native `additionalContext` and Stop `decision:block` reason text become
user records with exact text; a block renders busy output. Responses are retained
in root `hook-responses.jsonl`. Hook commands must also be allowed by the runner.

JSON uses the workspace serde dependencies. Safe SIGTERM handling uses pinned
`signal-hook`, avoiding first-party unsafe and inherited signal-mask changes.
The custom integration test executable dispatches the runner's launch/measurement
shims and runs each candidate inside its inherited containment. The tmux case
uses a foreground server and only an explicit socket beneath the fixture root.
Linux signal/tmux acceptance remains pending until the runner exposes equivalent
support; no uncontained fallback is used.
