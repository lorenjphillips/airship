# default framework

An orchestrator owns a scope and coordinates build, review, resolve and gate lanes. Every lane
runs in a git worktree. Trusted runners fetch metadata, invoke a restricted agent turn through
`airship exec`, then push and post through `gh`; no lane requires Full Access permissions.

A lane's system prompt holds only the brief sections that read the same for every lane on the
host, so lanes can share a cached prompt. A section meant for one role, or one that uses the unit,
task, repository, runtime or permission, goes in the first message instead, with the lane's name,
the role prompt, any extra task text and the task context. The task context is compact JSON
without empty values or fields no task reads. When it is longer than 20,000 characters, all of it
is written to `task-context.json` in the unit directory with one field per line, so a lane can
page through it, and the message gives that path and the first 4,000 characters. `task.md` in the
same directory is the task part of the message as sent; `prompt.md` keeps the text given at launch.

After a build, review, resolve or gate produces a result, the runner removes the managed
worktree’s root Rust `target/` before reporting completion, including on failure or blockage.
Cleanup verifies the canonical worktree path and its device and inode against the runner’s
working directory. It skips symlinked targets and any target with tracked files, regardless
of case. The walk never follows links and stops at device boundaries, 64 directory levels
or one million entries. Linux also rejects same-device bind mounts with `openat2`.
A cleanup error warns and preserves the lane result.

A gate result names what went wrong in `data.failure`: `command`, `timeout` or `toolchain`.
The summary carries the first error line, `data.first_error` up to ten lines from there, and
`data.tail` the last 40 lines with stdout and stderr in the order they were written. A run
stops after `gate.timeout_minutes` (default 60). A `toolchain` failure needs both a
`requires rustc` line in the output and a host `rustc` older than the numbered channel in
`rust-toolchain.toml`; any other failure is the command's. After the gate changes the path as below,
the version in the `error: rustc … is not supported` line is compared instead. When
rustup already has that channel and the first `cargo` or `rustc` on the path is another version, the gate puts the named toolchain's
directory first on the path. It never installs one. Placement does not probe compilers;
use `gate.host_tags` to keep gates off a host. Timeout and toolchain failures set
`data.infrastructure`, skip the PR bisect and run again on resume. When a bisect run times out,
`data.bisect` is `timed out` and `data.first_bad_pr` is null.

`airship lane gate main --set "gate.command=make test"` changes a setting for that lane only. Text
is kept as typed; a bare `null` clears it. An unknown setting, a value of the wrong type or an empty
`gate.command` refuses the launch. A gate whose command was set this way does not count as a main
gate, so `gate-due` still nudges.

A gate on a ref runs `.airship/gate` from that ref, while `--prs` runs the default branch's copy.
When the ref adds, edits or removes the script relative to where it left the default branch,
`data.gate_script_changed` is true, the summary says so and the lane shows a `gate script changed`
chip. The gate still runs, and its status is unaffected. The value is null without a ref, with
`gate.command` set, or when the default branch cannot be compared.

Before a gate runs, rebuilding its dependencies may take `gate.timeout_minutes` in total, but never
less than 15 minutes. Other lanes keep the 15 minute bound. A framework's own `move.rehydrate` hook
keeps its `timeout_s`.

Finished lanes go to history by themselves. Use `airship lane reap <name>` to archive one at
once, or omit the name to archive all eligible lanes on the selected host. Reap selects by name and closes by immutable ID.

Tiers set effort only. Configure models through airship. Tune settings with `airship framework
settings`; replace one block with `airship framework new mine --extends default --block roles.build`.
Use `airship framework eject` to own the entire policy, or `airship framework use none` for core only.
Replace the forge helper to use a different forge. Runners checkpoint completed steps in `runner.json`.

When a build PR's owner label is missing, the forge helper creates it with `gh label create`
and retries the PR step (an already-existing label is harmless). If label creation fails,
the PR opens without that label, with a note in its body and an `owner label missing`
warning chip in the lane result. Other PR errors still fail the step. Rerunning after a
PR failure reuses completed fetch, agent, commit and push checkpoints and retries only
the PR step; a completed PR checkpoint also retains any label warning.

Titles, descriptions, comments and reviews are cleaned before a runner posts them. A path inside the
lane's worktree becomes relative to the repository. A path under the user's home, the Airship home,
the unit directory or a temporary directory keeps only its file name, and a markdown link to one
keeps only its text, as does any `file://` link. Web links, relative paths and system paths stay as
written. The text must then no longer contain either home and must pass the repository's `commit-msg`
hook, run with `git hook run` (Git 2.36 or later) on the title, a blank line and the body, or on the
body alone for a comment or review. The hook's edits to that text are ignored, and a repository
without the hook posts as before. A refusal fails the lane without posting; its error names the
operation and the reason but not the matched text. The branch and commits stay, so a resumed lane
retries the post once the hook accepts the text.
