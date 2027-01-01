# Changelog

## Unreleased

- `airship transcript --follow` reports a Claude tool call when it starts and the reply while it streams, in a separate
  `live` value that the committed rows replace. The apps do not show it yet.
- Airship remembers an oversized unit list or an unreadable saved spec until the unit data changes, instead of
  reading it again for every request. Temporary read errors recover without a write. Background checks, runtime
  observations and waiting launches slow down while storage refuses requests and return to their usual pace on
  the first success.
- Commands that agents read print less. `lane ls` prints the same compact lines as `ls`, and `queue ls` and
  `history ls` print one line a row; `--json` keeps every field. Unit rows carry only messages still waiting, and
  `queue ls` keeps the recent delivered ones. `guide` and the installed skill list public commands only, and a wrong
  flag no longer prints `error:` twice.
- An answer to a question shown while a session starts is no longer reported as failed after it worked, including when
  a second question follows. An answer that stays unconfirmed holds queued messages for at most 10 seconds instead of
  the whole launch, and the question can then be answered again. An answer that was never sent says so.
- Answering a startup question again also works after a lost arrow key and in a resumed session, and repeating the
  second answer no longer reports failure. A half-drawn screen no longer counts as an answered question.
- A session that moves back to a Mac lands in the project folder it left there, on its branch, with ignored files such as
  build output and local settings in place. If that folder changed meanwhile, is used by another session or is not
  trusted, the session gets a new folder as before and the original stays as it is. `move check` says which.
- Unnumbered Claude questions are read more carefully. Choices that may be one long choice wrapped onto two rows are
  left to Terminal, a dialog with `No, exit` next to another choice is recognized, and a question quoted in the
  conversation is no longer taken for a live one.
- A message held by an open dialog or a starting session is checked once a second instead of four times, and a tmux
  that does not answer delays a status pass by 10 seconds instead of 20.
- The service does less while sessions work. It saved a session again every second its terminal drew, and sent every
  retained transcript event with each save; it now saves only when something it shows or uses changed, and sends only
  new events. It reads a terminal's state and screen with one tmux command instead of two, follows a busy transcript
  at most twice a second, and checks runners and messages waiting for a turn once a second instead of four times.
- The service stays quiet on machines with a long history. Any saved change, even a title check once every five
  seconds, made it read every closed session again. It now does so only when a session itself changes, and reads
  history when asked for it.
- Moves send only the project history the destination lacks. Airship finds it in another copy of the project there, or
  in the copy an earlier move left. Large histories no longer stop a move: up to 16 GB goes ahead in parts while the
  session keeps working, and only what was committed since is sent once it stops. `move ls` shows how far the copy is,
  and a lost connection or a restart continues it. A move is refused before the session stops if the space is short.
- `move check` and the app's move sheet show how much project history will be sent; the app always said 0.0 MB. The
  check fails when a history over 100 MB does not fit on either Mac, or is over 16 GB.
- A Claude session moved to a Mac that does not trust the home folder starts there. Claude asked whether it could
  use Airship's own launch folder, so the session never started and the move was rolled back. A move that is called
  off no longer leaves a dead terminal on the other Mac.
- One stuck request can no longer take the service down. A read ends at its time limit with a retryable error, and a
  request gives its connection back when its client leaves; a write that has started still finishes. `doctor` and
  the "connections are in use" error name the requests that are stuck.
- The service restarts itself when it has made no progress for three minutes while commands fail, at most three
  times an hour. Writes cut off by the restart are recorded as uncertain and never repeated. `doctor` shows when it
  happened and which requests were open. This needs the host service manager; without it the stall is only recorded.
- Confirm long messages a working Claude session received. Claude records them inside paste tags that Airship did
  not recognize during a turn, so they stayed unconfirmed. Messages already waiting this way settle by themselves.
- When the same text was sent twice, its record confirms the newest send before it, never an older one. Messages that
  stay unconfirmed keep their reason, and checking them on a long transcript no longer holds up the session.
- Several messages sent at the same moment can no longer lock up the service until it is restarted.
- Moves started at the same moment take turns at the preflight hook instead of failing. If the wait runs out, the
  error says to try again. `whoami` now says that a unit may start and move sessions, as it always could.
- A cleared session no longer stays `starting` and holds its resume text when its first reading is lost. Airship
  reads the new conversation again at once and keeps retrying until a reading is saved.
- Codex sessions move to a folder the destination has not trusted yet. Codex renamed the second option of its
  folder trust question, so Airship no longer recognized it and rolled the move back.
- Lanes ride out a service restart however long their turn has run. Before, a lane more than ten minutes into a
  turn stopped at once. One that does stop resumes as soon as the service starts and says so in status and the apps.
- Submit long messages in named Claude sessions. A message that scrolled the input box was typed but not
  submitted, and the next one was added to it. Nothing is pasted unless the box is recognized as empty, and
  `queue ls`, `show` and `status` report text left in an idle session's box, also when delivery is unconfirmed.
- Deliver queued messages while Claude or Codex is working, once each and in order. `queue ls`, `show` and
  `status` say why a message waits, and report a fault when an idle session has not taken one for a minute.
- `airship refresh` works for Claude sessions. Airship asks for a handoff, clears the conversation once the file is
  written, confirms the new conversation and resumes it from the handoff. If a step can't be confirmed it stops,
  keeps the resume text back and says why in `refresh.failure`. Sessions over their context limit now refresh by themselves.
- Approving a setting change no longer reports updated hosts as pending when a later host's push fails to record.
  Fractional context limits save cleanly: `0.57` is stored as 57%.
- `airship tick` no longer overflows the service's stack in debug builds.
- Deliver long messages to idle sessions. Text that scrolls inside the input box is submitted,
  suggested prompts count as an empty box, and nothing is pasted onto leftover text. A queue held
  by text in the box says why, and what to do, in status and the apps.
- Read a transcript while its runtime is still writing. `airship transcript` and chat no longer fail with
  "This changed before the update applied" when a record lands during the read. A `--session` read of a
  transcript over about 8 MB can still time out while it is first indexed; retrying continues from the part
  already indexed instead of starting over, even while the file grows.
  Search and usage return partial results with a warning when a transcript is rewritten while it is indexed.
- Tie lanes to the orchestrator that launched them. `stop` and `close` need `--with-lanes` when lanes are
  running. Stopping or closing an orchestrator closes all its lanes and leaves unsaved work on disk.
  A stop without the flag never stops a live lane on any host; lanes left running are listed in the result.
  The iPhone app shows how many lanes will stop before you confirm.
- The Mac app nests running lanes under their orchestrator, including lanes on other hosts. A finished lane shows
  only when it is held for unsaved work or an unanswered question, with the reason. History groups sessions by
  orchestrator, then "Started by you". Stop and Close warn how many running lanes will stop too. Finished lanes only play a sound, and an orchestrator's finished notice waits for its lanes.
- `ls` and `status` count stopped units per owner; `--all` lists them. `lanes.max_depth` limits lane nesting.
- Move finished lanes to history by themselves within about a minute. A lane stays listed while it has unsaved
  work or an unanswered question, and `lane.held` says which. A lane cut off by a reboot or crash is never closed
  by itself: it stays listed until you restart or close it, and its owner is told. History rows keep their owner's ID and title, and
  `history ls --owner` filters by it.
- Compute lane status from the PR's current facts, and guard PR feedback: stale messages are withdrawn, comment-only
  wakes stop after 10 in a row, missing checks are flagged after 15 minutes, and a lane restarts at most 3 times in
  5 minutes.
- Make the service safer around reused process ids, sleep and lost connections. Session records
  left by an earlier process with the same id are ignored, time asleep no longer counts towards
  idle, stall, restart and move limits, host reconnects follow the cause of the failure, and a slow
  `status --watch` is disconnected and resynced from a snapshot instead of holding up the service.
- A runner step waits as long as a busy service asks before it retries, up to 15 minutes. After a lost
  connection, the Mac app reconnects the conversation on screen first and reloads other hosts one at a time.
- Show friendly names for new Claude threads again. A generated unit name such as
  `project-1a2b3c` is no longer passed to Claude as the session name, so Claude titles the thread
  itself, and existing threads fall back to their first message. Names you choose still show.
- Keep up with new models and runtime releases. Default tiers use Claude's moving aliases unless
  you pin a model, and the model list comes from the runtime itself. `airship runtimes update
  [--host all]` updates runtime CLIs that no unit is using and reports old and new versions.
  `airship doctor --mesh` reports each host's runtime versions, warns about hosts that are behind
  and still answers when one host stalls.
- Name why a gate failed: a timeout, a toolchain older than `rust-toolchain.toml`, low disk space, or the command
  itself with its first error line. Gate output keeps stdout and stderr in order, and the limit is
  now `gate.timeout_minutes` (default 60) instead of a fixed 15 minutes.
- Rename a thread at any time. `airship title` and the app's Rename no longer fail while a launch
  or turn is in flight: the edit is fenced on the conversation instead of the unit revision, an
  integer `--conversation-revision` is accepted, and Rename stays enabled while the composer or
  terminal has focus. A title change never disturbs in-flight delivery.
- Name every new thread automatically. A thread started with a prompt is titled in its launch
  transaction, Claude's own generated session title is read from the transcript, and the first
  usable input names a thread whose opening message was a greeting. A manual title always wins.
- Rebuild the Mac usage popover around plan limits per signed-in Claude Code and Codex account,
  read from the cached `accounts ls` snapshot, with token spend per machine as a collapsed section.
  `accounts ls` windows add `window_minutes`, `observed_at` and `state`, and an account keeps its
  last limit reading after its sessions close.
- Adopt Formation, the three-chevron identity, across Mac and iOS icons, app lockups and
  GitHub branding. Export matching SVGs, favicons, social previews and a downloadable brand kit
  from the shared geometry source.
- Honor the host permission mode when resolving role access: a role's `allow` narrowing now applies
  only to `ask` and `auto` launches, so orchestrators on Full Access hosts are no longer read-only.
  Status and `show` report the applied mode and `permissions.read_only`. Running units keep their
  old launch flags until restarted (`airship restart <unit>`).
- Stamp framework tick nudges once: core owns the `[airship-tick HH:MM id]` prefix and strips stamps
  that older hooks still add.
- `doctor --mesh` reports reachability separately from a peer's own failing checks and shows those
  checks' remedies. Runtime login checks name the managed or shell context and, on macOS, explain
  split credential stores with the `airship runtimes sign-in claude --host H` remedy.
- Detect expired Claude and Codex sign-in screens as `login` blocks, so units show Needs You and
  notify instead of looking idle.
- Explain slot use: help and docs say every live unit (including orchestrators and in-place
  adoptees) and reservations occupy slots; `no_capacity` lists what occupies them, names the host
  and suggests `--host auto` or the hosts that accept the role. Explicit `--host` starts report only
  that host.
- Adopted sessions without model or effort flags show them as unknown (runtime default), and
  reparent or restart never adds them. `adopt --reparent` warns about `remain-on-exit` and wrapper
  shells; the docs describe migrating sessions from another supervisor.
- Add `framework show --render ROLE [--host H]` to preview the brief a role receives, read-only.
- Fix the Terminal tab on remote units: `init`/`host deploy` install the bundled terminfo entry
  (recorded for uninstall) and remote attach falls back to `xterm-256color` when it is missing.
- Add Open Shell (`attach UNIT --shell`): a plain login shell in the unit's working directory on its
  host, beside the agent's Terminal.
- Trust the folder Codex and Claude actually check for linked git worktrees, so worktree lanes no
  longer stop at the trust dialog.
- Make the test bootstrap guard robust to concurrent test runs and live runtimes on the same host.
- Chat works for in-place adopted Claude and Codex units; `transcript` reports a `reason` when no
  conversation can load, and the Chat pane shows it with Retry and Open Terminal instead of
  switching to Terminal silently.
- `adopt --reparent` renders and validates the complete replacement launch before stopping the
  source agent, and `framework validate` checks `{{#each hosts}}` bodies against a sample host.
- Codex units record their session id reliably, including several lanes started at once and
  rollouts that appear late.
- Every launch path (`start`, `lane <role>`, `lane run`) records the calling unit as `parent`,
  across forwarding.
- The `unattended` permission mode is labelled "Full Access" everywhere users see it; mode ids,
  flags and config values are unchanged.
- Busy Codex units no longer report `idle`: the live working indicator wins over an older
  completed turn.
- The Mac app's sidebar is a file tree: lanes and agents sit indented under the session that
  started them, collapsed with a count. Command lanes and finished lanes get native detail views,
  and running agent lanes open as read-only Chat with an explicit Take over.
- New (⌘N and the New menu) opens a draft Chat for every kind with kind, runtime, host, folder and
  model choices; nothing starts until the first message is sent, and Terminal on a draft starts the
  session without a message. The app never defaults into a running lane's worktree.
- `start` refuses a folder inside a live unit's own worktree, naming that unit;
  `--allow-shared-worktree` overrides it.
- `doctor --mesh` from the controller no longer reports reachable peers as unreachable: the peer
  probe uses a single read-only doctor hop.
- The default build runner creates a missing owner label for its PR, or opens the PR without it and
  warns, instead of failing a lane whose work is already committed; reruns retry only the PR step.
- Empty detail pages center their message and actions.
- Switching a unit to Terminal closes its Chat follower immediately, so stale Chat or dialog reads
  cannot reappear.

## 1.0.0

Initial release.

- Manage Claude Code and Codex sessions on macOS and Linux hosts over ssh and tmux.
- Place orchestrators, lanes and agents by host capacity; inspect status and attach terminals.
- Collect decisions in a human inbox and relay answers verbatim through the ready gate.
- Refresh context, manage model defaults and context limits, and restart resumable sessions.
- Move workspaces, sessions and decisions between hosts with preflight, verification and recovery.
- Use the bundled default framework, extend individual blocks, bring your own or choose `none`.
- Drive the same noninteractive CLI from scripts, agents and the Mac app using versioned JSON.
- Install a native executable with checksum verification and recorded integrations.
- Use the macOS app with light/dark appearance, keyboard navigation, alternate icons and bundled CLI setup.
- Build signed, notarized universal DMGs with the local release tooling.
