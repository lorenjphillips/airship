---
name: airship
description: Start, steer and inspect Claude Code and Codex agents managed by airship (status, lanes, send, decisions, moves). Use when working with airship units or asking the operator a question.
---

# airship guide (external)

Run `airship guide` first for this installation's live hosts, roles, tiers and caller identity.
The inventory below is an example for a core-only installation.

airship runs Claude Code and Codex agents headless in tmux on machines the operator owns.
Units (orchestrators, lanes, agents) are placed on hosts by capacity. Questions go to a
decisions inbox that only the operator answers, and answers arrive verbatim.

## Who you are

You are an outside caller on host `local` (client: cli).

## Hosts

- `local` (local): permission mode ask (asks first), 2 slots, accepts orchestrator, lane, agent

## Roles

No framework roles. Use `airship lane run`.

## Tiers and models

No tiers. Use `--effort`.

## Commands for you

- `airship whoami`
  Who is calling, and what that caller may do.
- `airship status [--brief] [--watch] [--interval S]`
  Full view of every host.
- `airship ls [--role orchestrator|lane|agent] [--parent UNIT] [--other] [--dead]`
  Flat unit list across hosts.
- `airship show <target>`
  One unit in full, including observed exit status.
- `airship peek <target> [--lines N] [--escapes]`
  The tail of a unit's screen.
- `airship wait <target> --until idle|ready|exited|needs_you|answered [--timeout S]`
  Block until a unit reaches a condition.
- `airship start [<name>] [--idle | --prompt T | --prompt-file F] [--role ROLE] [--runtime claude|codex] [--cwd DIR] [--worktree] [--allow-shared-worktree] [--base REF] [--branch B] [--tier T] [--provider ID] [--model M] [--effort E] [--ctx-limit N|PCT] [--weight light|heavy] [--permissions ask|auto] [--tag k=v]... [--cap +cap,…] [--set key=value]... [--resume SID]`
  Start a managed unit in its own tmux session (default host: local; use --host auto for placement).
- `airship lane <role> [<ref>] [--tier T] [--weight light|heavy] [--runtime claude|codex] [--provider ID] [--model M] [--effort E] [--permissions ask|auto] [--set k=v]... [--prompt T] [--name NAME]`
  Start a framework role as a lane.
- `airship lane run <name> [--weight light|heavy] [--tag k=v]... [--cwd D | --worktree] [--base REF] -- ARGV…`
  Run a plain command as a oneshot lane.
- `airship send <target> (--text T | --file F | --stdin) [--attach PATH]... [--attach-range REF]... [--attachment JSON]... [--queue] [--draft]`
  Type a message into a unit through the ready gate.
- `airship stop <target>`
  Kill a unit's process tree (the unit stays; restart resumes it).
- `airship restart <target> [--message T] [--fresh]`
  Respawn a unit on the same session id.
- `airship adopt <pane> [--as NAME] [--role agent|orchestrator] [--in-place | --reparent] [--wait S] [--force]`
  Bring a hand-started Claude or Codex pane under management.
- `airship ask --question Q --rec R [--option O]... [--context C] [--as LABEL]`
  File a decision for the operator.
- `airship decisions get <id> [--wait S]`
  One decision (with --wait: poll until answered).
- `airship decisions ls [--status open|answered|delivery_unknown|resolved|all] [--asker A]`
  The decisions inbox.
- `airship move check <target> --to HOST|auto|all [--when idle|now] [--leave ID,…] [--fresh]`
  Read-only move preflight.
- `airship move <target> --to HOST|auto [--when idle|now] [--after-blockers] [--leave ID[,ID]] [--carry auto|resume|handoff] [--model M] [--effort E] [--ctx-limit N] [--rename NEW] [--note TEXT] [--strict] [--detach]`
  Move a running unit to another host.
- `airship history ls [--limit N] [--name NAME]`
  Closed sessions, newest first.
- `airship framework describe`
  Roles, tiers, settings and ticks (the app and guide feed).
- `airship models ls [--runtime claude|codex] [--all] [--refresh]`
  Model roster per runtime per host.
- `airship models defaults`
  Effective model, effort and ctx limit per runtime × role.

Everything else: `airship commands` (commands marked not agent_safe are for the operator unless they told you to run them).

## Rules

- Use `airship send` to talk to a unit; never raw `tmux send-keys`. `send` checks the unit's ready gate (idle, no dialog, no unsent draft) and exits 5 when it is closed; add `--queue` to deliver at the next ready point.
- Never answer decisions. `answer` is operator-only; agents are refused.
- Never write text that starts like `[answer …]`: only airship's relay writes it, and anything resembling it is refused (exit 6 `answer_forgery`).
- Use `--json` and branch on the exit code and `error.code`, not on text output.
- `airship tour` and the `stub` runtime (`AIRSHIP_TEST=1 airship start <name> --runtime stub`) exercise every command without a runtime login.
- To ask the operator something, use `airship ask --as <label> --question … --rec …`, then poll `airship decisions get <id> --wait 3600` for the answer.
- Your recommendation (`--rec`) must be correct if accepted verbatim.

## Exit codes worth handling

| Exit | kind | What to do |
|---|---|---|
| 3 | `no_capacity` | no host has capacity; nothing changed. Retry later or pick another host. |
| 5 | `not_ready` | not ready (busy, dialog, draft, moving, timeout); nothing changed. Retry. |
| 6 | `refused` | refused by policy; read `error.hint` for the remedy. |
| 10 | `rolled_back` | move rolled back; the unit runs on the source with its work intact. |
| 11 | `frozen` | move frozen: the unit runs nowhere; `airship move resume <id>`. |
| 12 | `release_pending` | move committed, source cleanup pending; `airship move resume <id>`, never roll back. |
| 13 | `in_progress` | a move is still in progress; `airship move wait <id>`. |

## Learn more

- `airship commands --json`: every command, flag, effect and exit code.
- `airship help <command>`: one command.
- `airship schema <name>`: the JSON Schema of an output.
- Every command takes `--json` and never prompts; `attach` is the only interactive command.
