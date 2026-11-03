# Airship.app

The macOS app is a thin client over the local `airship` CLI. It answers one question at a glance, "does anything need me?", and lets the operator act without opening a terminal. It has no logic of its own for hosts, tmux, ssh, git or runtimes. Every read and every action is an `airship … --json` call.

Related specs: `00-architecture.md` (parts and data flow), `cli.md` (commands, envelope, exit codes, output shapes), `config.md` (keys the Settings window edits; permission modes and their copy, §6), `tmux-and-decisions.md` (server hosting, other panes, adopt, decisions, dialogs, notification events), `moves.md` (move protocol, preflight report, states), `frameworks.md` (`framework describe`, chips), `runtimes.md` (models roster), `testing.md` (fixtures, app CI leg).

Visual and interaction authority: [docs/design/system.md](../design/system.md). Its tokens, controls, brand, keyboard table and onboarding override the visual descriptions here.

Scope: macOS 15+, distributed as a signed and notarized GitHub Releases DMG or built from source (`app/build.sh`). The CLI supports Linux hosts; the app does not run on Linux.

---

## 1. Principles

Decision answers awaiting native confirmation remain disabled. During the CLI's bounded grace,
`delivery_pending:true` shows “Confirming answer…”. A successful `answer` result with
`delivery:"unconfirmed"` does not produce a failure message or authorize retry. After grace the
unknown card offers Check Terminal and explicit resolution. A reconciled status frame removes
the card from Needs You and Chat. Synthetic previews: `decision-confirming`, `decision-unknown`.

1. **Thin client.** The app spawns only the local CLI. It never runs `ssh`, `tmux`, `git` or `gh` itself. The one exception is `Airship --tmux-server`, the launchd helper in §11. The Explorer (§11.3) reads this Mac's own disk to draw a file tree; it never lists or copies anything on another host (uploads go through `airship upload`).
2. **Small is the feature.** One native window: a source-list sidebar and a detail its selection drives (a unit’s native conversation with a terminal toggle, or the Needs You, Moves and History pages). A Settings window and sheets. Nothing else.
3. **Every field is optional.** `Model.swift` decodes `airship/v1` with every property optional and unknown keys ignored. A missing field hides that part of the UI and never fails decoding.
4. **Branch on strings, not numbers.** The app reacts to `error.code` and `error.details.outcome`, never to numeric exit codes.
5. **Nothing silent.** Every failed action shows the envelope's `message` and `hint`, with a "Copy command" button whenever the hint contains a command.
6. **Operator identity.** Every spawn sets `AIRSHIP_CLIENT=app`. Operator-only commands get their explicit flag (`--operator` or `--confirm "<phrase>"`). The audit log records `client: "app"`, and permission records show `changed_by: "operator (app)"`.

---

## 2. Data flow

### 2.1 Locating the CLI
The app uses the first of these that exists and is executable:
1. `AIRSHIP_CLI` env;
2. Settings → General → "CLI path" override;
3. The native CLI shipped inside the app bundle;
4. `$AIRSHIP_HOME/bin/airship`, where `AIRSHIP_HOME` is taken from the env, falling back to `~/.airship`;
5. Absolute directories in the app's normalized executable search path.

An update must stage the app's bundled CLI as well as the installed CLI. A healthy installed
service does not prove that a different bundled client completed its handshake.

At launch, and when the CLI path changes, the app runs `airship version --json`. If `data.schema != "airship/v1"` or `data.version` is below the app's `MIN_CLI` constant, the app shows the "Update the CLI" state (§4).

### 2.2 The status feed (one long-lived process)
The app keeps exactly one feed process:

```
airship status --host all --watch --interval 5 --json
```

- **Output.** The process writes standard event envelopes to stdout, one line per event (`cli.md` §2.4): `{"schema":"airship/v1","command":"status","host":"<invoking host>","event":{…}}`, where `event` is one of:
  - `{"type":"host","host":"box-a","ts":…,"data":{…one status.hosts[] object…}}`, a full frame for one host, sent only when that host's status changed;
  - `{"type":"host_beat","host":"box-a","ts":…}`, sent when nothing changed;
  - `{"type":"host_error","host":"box-a","ts":…,"error":{code,message,hint}}`, for unreachable or failing hosts.
- **Remote hosts.** For each remote host, the controller's watch holds one long-lived `ssh … .airship/bin/airship status --watch` stream instead of spawning Python per interval. This is a `cli.md` §2.4 contract.
- **Refresh now.** Writing a line (`refresh\n`) to the feed's stdin asks for an immediate frame from every host. The app does this after every action. Writes are nonblocking; a full pipe already holds pending refreshes, so another request is coalesced. A broken input pipe reconnects without terminating the app. EOF on stdin is ignored and does not end the watch.
- **Restarts.** If the feed exits, the app restarts it with backoff 1, 2, 5, 10, 10… s. While it is down, the header shows "Reconnecting…", and every row keeps its last state drawn as stale (§6.2).
- **Interval.** The interval is 5 s while the window is visible, and 15 s when it is hidden, or the screen is locked. The feed is restarted with the new interval when this changes, at most once per 30 s.
- **Decoding.** Frames are decoded off the main actor. A frame is applied only if its hash differs from that host's last frame.

The app starts in Starting, then Connecting after the executable version is checked. Setup is
shown only after a missing executable, incompatible version or installation prerequisite is
established. `service status` must report `ready:true` before dependent doctor, inventory and
framework reads. Otherwise the app invokes `service ensure --operator` once with a ninety-second
client deadline. This operation can recover an already recorded owned service; it never installs
one. Missing registration opens setup; changed ownership, authentication and handshake failures
retain their exact diagnostic stage and recovery command. The feed starts before optional
startup reads and has an independent lifetime.

Feed loss changes the app to Reconnecting while retaining cached rows, selected session, composer
and attachments. Four failed reconnections show Offline; explicit nontransient startup refusal
shows Failed. A fresh feed observation establishes Connected. Local connection status and the
selected host's status appear inline, with Reconnect for this Mac or Recheck for another machine.
Unavailable hosts disable message submission. Other hosts remain usable when one remote host is
unreachable. First launch and explicit retry recheck connection readiness after asynchronous
resolution. Launched configuration changes preserve the original session and offer a separate
local New conversation until an atomic unused-session replacement operation is available. Shutdown fences new mutations and invalidates both queued callbacks and outstanding startup
reads; old results cannot reopen the feed or overwrite newer inventory.

Only a fresh full frame from the affected host clears a corresponding safe-read connection
warning. A heartbeat, another host, or an unsuccessful frame is insufficient. Failed and uncertain
actions retain their own recovery; background read failures cannot replace an uncertain action's
warning. Reconnection never replays starts, messages, answers or other mutations. Native safe-read
retry bounds belong to the service contract. Failed model reads are not cached as successful empty
rosters.

### 2.3 Cost budget
These budgets are asserted in `testing.md` (the app leg plus the e2e harness with 3 fake hosts and 20 units):

| Item | Budget |
|---|---|
| Processes alive in steady state | 1 local `airship` (feed), plus one transcript follower for the visible chat; remote transport belongs to the CLI |
| Feed CPU on the app host | ≤ 1 % averaged over 60 s at a 5 s interval |
| Per-host status work per interval | ≤ 150 ms CPU, ≤ 40 pane captures (the host sets `truncated:true` beyond that) |
| Frame size | ≤ 256 KB per host; history is capped at the last 20 entries per host in status |
| App main-thread work per frame | ≤ 4 ms (diff-applied; no full list rebuild) |
| Actions | one-shot `airship <cmd> --json`, max 4 concurrent, 30 s timeout (120 s for `start`, `adopt`, `host add`, `init`) |

### 2.4 On-demand reads (never in the feed)
| Read | Command | Cache |
|---|---|---|
| Inventory | `airship host ls --json` | until a host command succeeds |
| Roles, tiers, settings schema | `airship framework describe --json` | until `framework use` or a `status.framework.identity` change |
| Frameworks | `airship framework ls --json` | when Settings opens |
| Roster | `airship models ls --host <id> --json` | 60 s, per host |
| Effective defaults | `airship models defaults --host <id> --json` | 60 s, per host |
| Preflight | `airship move check <host:unit> --to all --json` | for the duration of a drag |
| Move detail | `airship move show <id> --json` | on hover, 5 s |
| Evacuate plan | `airship evacuate <host> --dry-run --json` | when the sheet opens |
| Doctor | `airship doctor --host <id> --json` | on demand |

### 2.5 Long operations
Moves, evacuations and adopts that wait (`adopt --wait`) run detached. The app passes `--detach` where the command has it. For `adopt --wait` it spawns the process with output to `$AIRSHIP_HOME/jobs/adopt-<ts>.log`, never a pipe, so quitting the app never kills the job. Progress always comes from the feed: `unit.move{}`, `host.moves[]`, and the adopting state of an `other` row.

### 2.6 Wake and sleep
- **On `NSWorkspace.didWakeNotification`:** invalidate the old feed generation and reconnect. The service owns resumed observation and move work; waking the app does not replay a mutation.
- **Idle-sleep assertion:** held while any move whose driver is the app's host is in `freeze`, `snapshot` or `transfer`.
- **No double notifications:** because every spawn carries `AIRSHIP_CLIENT=app`, each host the feed reads records `state/app_seen.json`, and that host's `notify.desktop: "auto"` channel stays quiet while an app has read it in the last 60 s (`tmux-and-decisions.md` §5.2). The app needs no heartbeat file of its own.

---

## 3. Window layout

```
┌ ● ● ●  ▯ ─────────────┬ planner ─────────── ▯ ⓘ ↻ ⇥ ◼  New  ⌕ ┐
│                       │                                       │
│ Filter                │   native conversation / Terminal          │
│                       │                                       │
│ Needs You           3 │                                       │
│ Moves               3 │                                       │
│ History             3 │                                       │
│                       │                                       │
│ Studio              ⌄ │                                       │
│ ● planner        ⌄  1 │                                       │
│   ● build-auth     2m │                                       │
│ ● docs-agent       2m │                                       │
│ Other Terminals  ›  1 │                                       │
│ Box B  Full Access  ⌄ │                                       │
└───────────────────────┴───────────────────────────────────────┘
```

- macOS 26 uses 28 pt custom toolbar controls without shared glass, a canvas-blended titlebar and an unpainted native full-height sidebar; native sheets/popovers own their outer frames and Increase Contrast outlines. Preserve content safe areas and macOS 15 chrome with compiler (6.2+) and OS availability guards.
- A `NavigationSplitView` with a unified toolbar. The sidebar (220–380 pt, ideal 260) lists Needs You, Moves and History, then one collapsible section per host whose header carries only nondefault permission text; units are one line each, children recursively nested under the unit that started them (`unit.parent`), collapsed by default. View › Show/Hide Sidebar is ⌃⌘S.
- The selection drives the detail. A unit opens Chat by default; other panes open Terminal; units without transcripts keep Chat with a reason and Open Terminal action (⌘W closes the detail and only detaches); a page shows the inbox or a table. The window title is the selection's name, there is no subtitle. Host and state appear in Details and tooltips.
- The toolbar carries Chat / Terminal and a unit-actions menu (Explorer, Details, Restart, Move, Stop), New (⌘N; choose the kind in its small menu) and Search (⌘K). The sidebar's filter narrows everything by name; ⌘F focuses it from the sidebar and opens conversation find from Chat.
- System text styles and semantic colours throughout (13 pt body, 11 pt metadata, monospaced digits). Orange means attention or Full Access; detail pages are leading-aligned with 20 pt margins (system.md §5).

---

## 4. First run and empty states

The app checks these in order and shows the first one that fails as a full-window setup screen. Each state has one primary button and a "Check again" button.

| # | Condition | Screen | Primary action |
|---|---|---|---|
| 1 | CLI not found (§2.1) | "Install the airship CLI", showing the install command from the README in a copyable block, and the paths that were searched | Check again |
| 2 | CLI too old or schema mismatch | "Update the CLI (found 0.9.2, needs ≥ 1.0)" | Copy update command |
| 3 | `airship doctor --json` reports fail `tmux.missing` or `tmux.version` | "tmux not found" / "tmux 3.2 or newer needed", with the remedy from the check. This replaces the old spin loop. | Check again |
| 4 | Not set up (`airship doctor --json` reports fail `init.missing`: no `$AIRSHIP_HOME` layout or no scheduler entry) | "Set up this Mac". The body explains that it creates `~/.airship`, installs the tick scheduler, and that agents will **ask before running commands**; Full Access stays off. A toggle, on by default, reads "Host the tmux server from Airship.app (stops repeated macOS privacy prompts)". | **Set up** runs `airship init --json`, then `airship server rehost app --json` if the toggle is on. The app combines `init.data.files_outside_home` and `server rehost.data.files_outside_home` to list every file written outside `~/.airship`. |
| 5 | Initialized, no units on any host | A normal host list in the sidebar; the detail shows "Nothing Running". | **New Agent** · **Take the Tour** (six in-app coach marks; no CLI calls or runtime) · **Add a Machine** (§5.3) |

Login at startup is off by default. It is a toggle in Settings → General.

---

## 5. Hosts

### 5.1 Host list
- The section order comes from `host ls --json`, which follows config order. The app's own host is marked "this Mac" and comes first. The legacy alias-to-host mapping is gone; ids and labels come from inventory.
- Each section shows:
  1. **Header:** the host name, plus a quiet Auto-review label or amber Full Access label when nondefault; Asks first is omitted from the header; the id, "this Mac", memory free (`metrics.mem_free_pct`) and capacity (`2/4 · heavy 1/1`) are its tooltip.
  2. **Units,** a recursive tree of same-host `parent` relationships, collapsed by default, with orphaned units at the top level and siblings sorted by role then name.
  3. **Arriving** rows for moves heading to this host.
  4. **Other Terminals · N,** collapsed (§6.4).
- **History** is a sidebar page: every host's closed units in a table, newest first. Resume runs `history resume <id> --host h`, then opens the terminal; Forget (a second press confirms) runs `history forget <id>`.
- **Header menu** (right-click): Permissions…, Defaults…, Doctor, Reap finished lanes (`reap --host h`), Evacuate…, Remove host….
- **Unreachable host:** after 2 missed intervals every status dot dims and stops pulsing and the section shows "Not reporting · 40 s". The last frame stays visible, dimmed.

### 5.2 Framework banner
A banner across the list top appears when `status.framework.warnings[]` contains `framework_missing` or `framework_incompatible`: "Framework 'mine' not found on box-a: running core only (no lane roles)". It has an "Open Settings" link.

### 5.3 Add host sheet
The default path is Set up with an agent: Claude Code / Codex, optional machine name or IP,
and one primary Start setup action. Read `host setup-prompt --runtime R [TARGET]`, start an
unnamed local orchestrator with that prompt, then open its native Chat. The prompt is already
submitted, so session replacement is frozen. Mock mode returns before any start or host mutation.
Copy setup prompt reads the same CLI brief and explains where to paste it (either computer;
the brief routes SSH config and proposal back to the controller). Connect manually progressively
discloses the existing id, SSH alias, label and permission controls; typed confirmation remains
required for looser manual modes. All failures retain message, hint and a copyable command.

Machine proposals appear in Needs You and in the proposing unit's Chat above the composer.
The shared DecisionCard renders every check row and an Add machine approval. Approval invokes
operator-only `host approve ID --operator`, which owns add/deploy/check and decision answer;
Not now answers normally. The app never executes SSH. Generic Accept all cannot add machines.
On success, Machine health keeps every host-check row visible with fix hints and copyable commands
where supplied; Recheck (⌘R) reads `host check ID`. Manual success stays on this checklist too.
Do not close the sheet on successful manual add until the user chooses Done.

### 5.4 Remove host
A confirm sheet ("Stops showing box-a. Units on box-a keep running.") runs `airship host rm <id> --force --json` (`--force` only forgets the entry; it never stops remote units).

---

## 6. Rows

### 6.1 Unit row
`[glyph] name ………… age | attention count` — one line.

- **Right:** the number of things the unit waits on you for (its open decisions and its blocking dialog) in orange, else its age ("4m") while working, idle or asked.
- **Tooltip and Details popover (⌘I, the toolbar's ⓘ):** `reason` or `last_message`, then the specs and chips below; the row draws none of them.
- **Chips,** in order:
  1. framework chips (`unit.framework.chips[]`, rendered generically from `text`, `tone`, optional `url` and `hint`; the app never learns what a PR is);
  2. a permission chip, only when `permissions.matches_host == false`: "Full Access · restarts at idle", "exceeds host" or "degraded";
  3. a `pending` chip ("model change at idle");
  4. a `model_warning` chip (amber);
  5. move chips (§9.4).
- **Context meter:** in the Details popover for units with `caps.refresh`, as `ctx_tokens / ctx_limit`: "182K of 700K · refresh at limit (derived 70 %)".
- **Hover tooltip:** activity title and meaning, runtime, `<model> · effort · ctx limit`, session id (copyable), started, cwd.
- **Context menu:** Open terminal · Send message… · Model & context… · Refresh context (refresh units) · Restart · Rename… · Move to ▸ <hosts> · Auto nudges on/off (refresh units) · Stop · Close to history.
  - Stop and Close to History act immediately from every control or shortcut. Stop keeps the unit; Restart resumes it. Close archives and removes it; History → Resume brings it back. A 30-second toast offers Restart / Bring back with ⌘Z while visible. Errors retain message, hint and copyable command; there is no modal.
- **Command mapping** (all take `--host <h> --json`):

| Action | Command |
|---|---|
| Send | `send <unit> --text T`. On `not_ready` the toast offers "Send when ready", which runs `send … --queue`. `answer_forgery` is shown as is. |
| Refresh | `refresh <unit>` |
| Restart | `restart <unit>` |
| Rename | `rename <unit> <new>` (one path for every unit; no app-only labels). The window title of a shown unit is also editable in place: click it, Return or clicking away saves a changed non-empty name, Escape restores it. |
| Auto | `auto <unit> on\|off` |
| Stop / Close | `stop <unit>` / `close <unit>` |

### 6.2 Status glyph
The glyph is kept from the source app, mapped from `activity`. Shape differs as well as color, so nothing relies on hue alone.

| activity | Glyph |
|---|---|
| `working`, `starting` | sky dot with a spinning arc |
| `refreshing` | sky dot with a spinning dashed arc |
| `needs_you` | red dot with a still red ring |
| `asked` | amber dot with a still amber ring |
| `idle`, `done` | green dot |
| `running` | sky dot |
| `shell`, `stopped` | muted dot |
| `failed` | red dot |
| `moving` | hollow dot with an arrow (the row is a ghost; §9.4) |
| `unknown` | muted dot with a dashed ring (nothing readable; never spins) |
| host stale | the last glyph with a dashed ring; nothing spins on stale data |

The ⌘/ sheet includes `StatusLegend`.

### 6.3 Needs you
The sidebar's first page (badge = open items) and the detail when nothing else is selected: a leading-aligned column of cards (max 1080 pt). It lists every open decision, then every `blocked{}` unit or agent `other` row, oldest first. The current card (the selected decision, ⌥⌘J / ⌥⇧⌘J, else the first) answers ⌘⏎ and the digit keys.

**Decision card** (from `host.decisions[]`):
- **Content:** the question; the asker ("planner on box-a", or "external: nightly-check" for `--as` askers); age; context, collapsible; options as chips; a free-text field.
- **Accept recommendation** is the primary button and shows the recommendation text. It runs `airship answer <id> --accept --operator --host h --json`.
- An option chip or free text runs `answer <id> --text T --operator`. The text is sent verbatim, never trimmed beyond trailing whitespace. Number keys follow the visible alternative order after the recommendation is removed; ⌘⏎ accepts the recommendation. Dialog number keys and ⌘⏎ use the currently visible filtered card, with the same fingerprint and capability guards as its buttons.
- **Accept all N recommendations** appears only when N ≥ 2. It needs a second click and runs `answer --accept-all --operator --host h` per host.
- **Moving decisions** (`status:"moving"`) are greyed: "moving with planner → box-b".
  - An answer typed now is stored in the app's answer queue (`~/Library/Application Support/Airship/queued-answers.json`, so it survives a quit), and the card shows "queued; sent after the move".
  - The app retries on each frame where the decision's status is no longer `moving`. An answer that gets `decision_moving` back is re-queued and is never dropped.

**Dialog card** (from `unit.blocked{}`):
- **Content:** a kind label (Permission, Question, Trust folder, Login, Bypass confirmation), the dialog text, one button per `options[]`, and "Open terminal".
- An option button runs `airship dialog <unit> --choose N --fingerprint F --operator --host h --json`.
  - Options containing "don't ask again" are styled secondary, with the tooltip "Changes this project's settings for the agent".
  - `dialog_changed` refreshes the card in place.
- `login` offers the shared per-host runtime sign-in flow and keeps Open Terminal as a fallback. `trust` continues in Terminal.

Uncertain decision answers (`delivery_unknown`) remain in Needs You and the asker’s Chat. Show the saved answer, “Answer delivery unknown” and a “Check Terminal” hint. Replace answer options and reply fields with the existing compact Open Terminal and Mark resolved controls. Resolution calls `decisions resolve <id> --operator`, sends no input and never asserts receipt. Unknown cards have no answer shortcuts; Accept All and queued move-answer retries exclude them. Failures retain their message, hint and copyable resolve command.

### 6.4 Other Terminals
- **"Other Terminals · N"** is a collapsed disclosure under the host's units. Rows come from `host.other[]`. Help reads “Terminal sessions on <host label> outside Airship. Select a row to attach.” A single row click explicitly activates its host and pane reference while retaining the native List selection. ↑/↓ follows the visible per-host order (units, then expanded terminal rows); Return attaches and focuses the terminal.
- Pane targets always open Terminal, including after a saved Chat mode or a feed refresh that replaces, reorders or temporarily omits `other[]`. Re-selecting the same pane restores Terminal. Chat / Terminal and the conversation shortcuts are unavailable for pane targets. Closing the detail only detaches.
- Rows have no ✕ and no rename. Each shows its activity dot, title and quiet status: “Idle shell”, “Running agent” or “Waiting for input”, with other activity titles as fallbacks. The command, folder, activity reason and `last_line` remain in help; adoption is never required to attach.
- **Context menu:** Attach · Adopt (`adopt <server>:<pane> --in-place --host h`) · Adopt as orchestrator… · Move to ▸ (adopt plus move, one operation, per `moves.md`). The menu items are disabled with `adoptable.reason` as the tooltip when they don't apply.
- **Adopt as orchestrator…** opens a sheet: "Restarts this Claude on the same conversation inside Airship once it is idle. Anything typed but not sent stays put until then." It has a name field. It runs `adopt … --reparent --role orchestrator --as NAME --wait 14400 --json` detached (§2.5). The row shows "adopting · waiting for idle".
- The group count gains “+” when host or tmux status is truncated. The `other-terminals` mock preview uses the remote idle shell, working agent and waiting runtime in `app/Fixtures/status.jsonl`.

---

## 7. Permission modes (Full Access badge and sheet)

Modes and copy come from `config.md` §6:

| Mode | Badge | Style |
|---|---|---|
| `ask` (default) | lock symbol + "Asks first" | neutral |
| `auto` | shield symbol + "Auto-review" | neutral |
| `unattended` | exclamation-shield symbol + "Full Access" | amber text and fill |

- **Visibility.** The badge is in every host header at all times. It is text plus icon, never an icon alone.
- **Badge dot.** A small dot is added when `permissions.policy_stale` or `permissions.degraded` is set. The tooltip says which: "box-a hasn't received the change yet (unreachable)" or "codex <ver> has no auto-review; running Asks first".
- **Footer.** It shows "N hosts with Full Access" in amber whenever N > 0. Clicking it opens Settings → Hosts.
- **Session bar** shows the resolved model. Before submission its popover changes launch overrides; afterward it runs `set` and echoes the CLI's application message inline.
- **Row → Model & context…** opens the same popover.
  - Under model and effort: "Restarts on the same conversation when it's next idle".
  - Under context: "applies now" (Claude) or "applies at restart" (Codex).
  - The apply popup offers next idle (default), next restart, or now.
  - It runs `airship set <unit> [--model M] [--effort E] [--ctx-limit N] --apply <choice> --host h --json`, and the toast echoes the CLI's "what applies when" message.

---

## 9. Moves

The protocol, preflight report and states are in `moves.md`. The app renders them.

### 9.1 Drag
- **Draggable rows:** units that are alive, not leased, and not `on_move: refuse`; and `other` rows that have a runtime. The payload is `airship-move\t<host>\t<unit-or-server:pane>`. "Move to ▸" in the context menu is the keyboard path to the same flow.
- **On drag start** the app runs `airship move check <host:unit> --to all --json` once. Each host section then shows a chip:
  - "checking…";
  - "drop to move" (accent);
  - "drop to move · 2 warnings" (amber);
  - "waits: merge in progress" (amber);
  - the first fail title, with the section dimmed to 40 %. Dropping there flashes the reason.
- The source host shows no chip.

### 9.2 Drop sheet
- **Header:** "Move fix-login".
- **Destination machine:** shared popup lists configured machines and permits changing the initial drop destination.
- **Checkout:** managed checkout by default, or a new checkout folder with a shared text field on the selected machine. New and missing folders are explained inline. The destination service validates absolute or `~/` paths and refuses nonempty existing checkouts; Swift never checks a remote path locally. The reported landing path stays selectable in the sheet.
- **Recovery:** folder refusal shows the message, remedy, copyable check command and Check again in the same sheet. Selecting managed checkout or another empty/new folder repairs the request without another modal.
- **When:** "At next idle (nothing is lost)" or "Now (the current turn is interrupted and re-run)".
- **Permissions,** always visible:
  - "box-b: Asks first" or "box-b: Full Access (runs tools without asking)".
  - When it differs from the source, an amber line is added: "This lane ran with Full Access on box-a. On box-b it will pause at permission prompts and show as needs-you."
  - "Change box-b permissions…" opens §7. The sheet re-runs the check when that closes.
- **Will carry:** the counts line, plus the names of carried ignored files.
- **Won't carry:** rebuilt dirs, plus left-behind items with reasons. Each leavable fail gets a checkbox, for example "Leave the dirty submodule vendor/x behind", which adds `--leave <id>`.
- **Plan:** session resume, handoff or fresh; repo source and history size; deps to install; services that will stop; the model used.
- **Checks** use the shared CheckList (§10): fails first, then waits and warnings, then "17 checks passed" (collapsed).
- **Button:** "Move", or "Move after it finishes" when there are waits (adds `--after-blockers`). It is disabled while checking, or while any fail is neither leavable-and-ticked nor resolved.
- **Run:** `airship move <host:unit> --to <dst> --when idle|now [--workspace PATH] [--leave …] [--after-blockers] --detach --json`. The sheet closes on `{move_id}`.

### 9.3 Command argv builder
`MoveSheetState.argv()` is a pure function with unit tests. It covers destination, folder, when, leave and waits. Checks capture the full request plus a generation. Every choice invalidates the report synchronously, and older async completions cannot enable Move. Rechecks clear prior success before awaiting the CLI.

### 9.4 Progress and terminal states
Progress comes from `unit.move{role, phase, peer, state, outcome, failed_phase, error, hint, warnings[], since}`.

- **Source row:** a ghost with a phase badge "→ box-b · <label>". Labels, by phase:

| Phase | Label |
|---|---|
| quiesce | waiting for idle |
| freeze | stopping |
| snapshot | packing |
| transfer | copying |
| prepare | rebuilding |
| start | starting |
| verify | verifying |
| go | handing over |
| release | cleaning up |

  Hover shows a phase stepper with timings from `move show <id> --json`.
- **Destination:** an arriving row, "from box-a · verifying".
- **Arrived rows** show "from box-a" for 10 min, plus chips from `move_notes[]`: deps, handoff, permissions changed, model changed, worktree kept.

A "Moves" strip appears above the hosts only while a terminal-state move exists:

| `move.state` | Copy | Actions |
|---|---|---|
| `rolled_back` | amber: "Move failed at verify: codex not logged in on box-b. Still on box-a, work intact. Select the original session to move again." (`failed_phase`, `error`) | Retry · Another Host when the record includes `unit_id`; Details otherwise |
| `frozen` | red: "Not running anywhere. Work is safe on box-a. box-b can't be reached to confirm it stopped." Before the fence it adds "box-a brings itself back at 14:32" (`self_heal_at`). | Retry now (`move resume <id>`) · Bring back on box-a… |
| `release_pending` | amber: "Running on box-b. Cleanup on box-a didn't finish." | Finish (`move resume <id>`) |

- **Bring back on box-a…** opens a confirm sheet:
  - body: "Only do this if box-b is off or gone. If box-b comes back with a running copy, you'll be asked which to keep.";
  - button: "box-b is down — bring back on box-a";
  - it runs `move rollback <id> --dest-down=box-b --operator --json`.
- **Details** opens `move show` in a sheet: events, phases, and the recovery commands, each with Copy.

Managed Move entries capture the optional immutable unit ID separately from the display label.
Drag serialization, destination preflight and final dispatch retain the same selector across
feed changes. Bound drags use `airship-move-v2` with exactly host, display name and immutable unit ID;
the legacy `airship-move` form accepts exactly host and display name. Extra fields never become
implicit ownership. Legacy and raw-pane payloads remain compatible. Historical move records currently
lack an immutable source binding; rolled-back rows offer inspection rather than reconstructing a
new Move from their old display name. Select the original current unit explicitly to move again.

### 9.5 Evacuate
- Host menu → "Evacuate box-a…" opens a sheet with the `--dry-run` plan (unit → host, or "stays: <reason>"), an "Include orchestrators" toggle, and When. The button "Evacuate N units" runs `evacuate box-a [--include-orchestrators] --when idle|now --json` detached (`--when now` is operator-only, so the app adds `--operator` to it).
- **Evacuate offer** (`moves.md` §20.5), only for the app's own host when it is in inventory and has movable units:
  - triggers: display sleep on battery, will-sleep, battery ≤ 15 %, or 3 network drops in 10 min;
  - it shows a banner and a notification. It never acts automatically, and it snoozes for 30 min when dismissed;
  - its copy: "Evacuate this Mac? Moves take a few minutes and need it awake."

---

## 10. Shared components

- **CheckList** renders any `checks[]` in the `{id, level|status, title|message, detail, remedy, command}` shape. It is used by move check, host add, doctor and framework validate.
  - Rows are grouped fail, then wait, then warn, then info, then pass (collapsed).
  - Each row shows its remedy and, when `command` is present, a "Copy fix" button with the argv shell-quoted.
  - macOS doctor ids `power.sleep`, `power.autorestart`, `power.womp`,
    `power.filevault` and `scheduler.login` use this same generic rendering; no id
    allowlist is needed. Passes have no remedy, laptop findings are info, and probe
    failures are info (`power.battery` / `power.settings` for shared probes).
    Conditions, levels and operator remedies are specified in
    [Always-on Mac doctor rows](cli.md#always-on-mac-doctor-rows).
- **Toast:** one line, auto-dismiss after 6 s; errors stay 12 s with "Copy command" and close sooner with ✕ or Escape. Persistent failures belong inline, not in toasts.
- **Confirmation:** permanent Forget and bulk Accept All keep a four-second confirmation toast. Stop and Close to History act immediately and offer 30-second toast recovery.

---

## 11. Embedded terminal and tmux hosting

### 11.1 Terminal
- The engine is Ghostty via `libghostty-spm`, pinned exactly in `Package.swift`. The integration is kept unchanged: the PTY, rendering, OSC 52 copy, bracketed paste, live font configuration and scroll handling.
- **Command:** `/bin/sh -c '<cli> attach <host>:<id>; touch <exit-file>'`.
  - `<id>` is a unit name, or `<server>:<pane>` for an `other` row.
  - For a remote host the CLI itself execs `ssh -t … .airship/bin/airship attach <id>` (`cli.md`), so the app holds no ssh code.
  - When the exit file appears, a banner at the top of the surface says "Attach ended · the unit keeps running" with one Reconnect; ⌘R re-attaches.
- **No raw shell.** The app never opens one. That way it can never become the starter of the user's default tmux server.
- **Env** for the attach process: `TERM=xterm-ghostty`, `AIRSHIP_CLIENT=app`, and `TMUX` unset.

### 11.2 tmux server hosting (TmuxHost.swift)
macOS charges privacy checks in a pane to the process that started its tmux server. When hosting is enabled:
- `server rehost app` writes the LaunchAgent `<AIRSHIP_BUNDLE_ID>.tmux`. That agent runs `Airship.app/Contents/MacOS/Airship --tmux-server`, which starts a child (not exec) `tmux -L airship -D` and waits out a server started elsewhere.
- The log goes to `~/Library/Logs/Airship/tmux-server.log`.
- `--tmux-server` mode has no UI and exits when tmux exits.
- Missing tmux is a first-run state (§4), never a retry loop.
- Settings → General shows `status.tmux.server.hosted_by`, and "switches when the server next starts" when `rehost_pending` is set.

### 11.3 Explorer and file drops
- **⇧⌘E** (View › Show Explorer, the trailing toolbar toggle, the palette) opens a local file source beside Chat or Terminal. The native inspector is resizable (200–420 pt, ideal 260); the system remembers its width and the app remembers visibility. On macOS 26 it wraps the navigation structure to span the full trailing edge, with its toggle in the inspector toolbar. On macOS 15 it retains the detail's under-toolbar inspector. Compiler and availability guards isolate Tahoe behavior.
- Explorer uses the sidebar's 32 pt rows, 13 pt labels, 11 pt secondary text and semibold headers, neutral rounded selection, 16 pt child indent and trailing disclosures. Native panel material owns Tahoe's rounded corners and Increase Contrast outlines. The leading sidebar loses its extra 8 pt horizontal safe-area inset on Tahoe; filter, selection and headers retain a common native gutter and 8 pt top clearance. macOS 15 keeps the original inset.
- The local tree starts at home (or `/` for a local unit outside home). Ancestors of the local unit's folder expand; its selected row carries the unit name when space permits (always available in help). Hidden ancestors remain visible; Show Hidden Files reveals other hidden items except `.git` and `.DS_Store`. Expanded folders refresh every 3 s while visible. Click a trailing disclosure or use left/right arrows to expand/collapse; double-click opens files or toggles folders. Multiple selection supports grouped drags within the app.
- Every row exports a file URL, including folders. Finder files can be dropped onto Explorer, the conversation, the composer or Terminal; Terminal also accepts folders. Chat refuses directories explicitly. Explorer routes to the selected unit's visible mode. Its Insert Path in Session menu uses the same route. Explorer is a local file source; dropping onto it adds files to the unit rather than moving files into the tree.
- Chat drops stage typed local attachment chips in the existing draft. Explicit Send uses native local attachment arguments or uploads to the captured remote host and sends destination descriptors. Terminal drops retain shell escaping and the existing paste path: remote files first go through `airship upload <files…> --host H --json`, and only a complete returned path list is inserted. Neither drop submits a message or Return. The batch keeps drag order. A selection/mode change keeps Chat attachments in the original draft; Terminal never pastes into another unit or a hidden terminal, and completed paths remain copyable for the original target.
- Drop targets show an accent outline and destination label (Terminal uses an outline). Inline progress and failures remain beside the composer, terminal and Explorer footer; failures include a message, hint and copyable command. Mock previews synthesize progress and errors without uploads or sessions.

---

## 12. New sessions

New and ⌘N open one local draft in Chat and focus its composer. No session or runtime starts until Send (or explicit Start in Terminal). No creation sheet is used. Repeating New focuses or retargets the same draft, preserving its text. Read-only configuration and model roster resolution use generations so stale host/kind results cannot overwrite edited choices; chips stay editable during resolution. Mock mode never starts, waits, sends or stops.

Defaults resolve in this order:

- Host: last host successfully used for this kind if still in inventory, otherwise the local inventory host, otherwise implicit `local`. Sidebar selection does not choose the host. Explicit Explorer host/folder arguments take precedence.
- Runtime: last explicit app choice on this host, configured `defaults.<role>_runtime`, installed signed-in runtime, then the CLI role default.
- Folder: Explorer's explicit folder, selected unit's directory on the chosen host if safe, first configured checkout sorted by key, safe recent folder, then `~`. Automatic defaults and recents exclude live lane directories, directories owned by live units, and paths containing `/.airship/worktrees/`. Returned unsafe paths are not remembered. Explicit choices are retained per host in the draft. Changing hosts restores that host's choice or resolves its defaults; another account's path is never carried across implicitly. Empty and `~` mean the selected host's home, including when passed in argv without a shell.
- Name: resolved by the CLI, with no positional name supplied by the app.
- Model, effort and context: remembered explicit overrides per host/runtime, otherwise the CLI resolution chain. Inherited values remain inherited.

The draft composer has kind, runtime, host, folder and model chips and a placement caption. Chip changes edit local state and never stop/start anything. ⇧⌘]/[ cycles chips without a terminal; native menu keys select values. The palette offers searchable entries for each known chip value. Host/kind changes re-resolve defaults; runtime changes reset model selection. Draft text and choices persist locally under `newDraft.v1`, including on close or selection changes, and restore on New. Mock preferences remain in memory.

The folder chip opens a chooser naming its machine, with current folder, registered projects,
host-specific recents, Home, Up, Refresh and optional path entry. Only the inventory local host
offers the native folder panel. Canceling that panel leaves the draft unchanged; a selected folder
is browsed before the user chooses Use this folder. Remote browsing uses the authenticated `folders`
read on the destination host. Directory names and Git checkout markers are read there; no local
filesystem interpretation or home expansion is used. Each response is fenced by a request generation;
host changes, newer navigation and dismissal invalidate old results. Loading and failures disable
Use this folder. Missing folders offer Home and registered/recent alternatives with a copyable failed
command. Empty folders remain valid. Load more follows the service cursor; refresh restarts paging.
Links are marked, followed only on explicit navigation, and display their resolved destination.

Existing configured repository keys provide an explicit association between distinct host checkout
paths. Choosing a folder uses only that host's path and does not infer a repository association or
change registration. Arbitrary folders and external repositories remain supported. This chooser
does not clone, move checkouts, copy credentials or ignored files, synchronize skills or push code.
There is no clone job to cancel or retry; existing explicit CLI worktree creation retains its own
contract. Runtime project/user skills are those already configured on the chosen host. Selecting a
folder preserves draft text and never starts a runtime or submits a message.

Configuration reads have an eight-second deadline; failure preserves the draft and prevents launch.
Model/default menus load independently and never gate first Send. A start with unknown outcome or
a successful response missing its address retains the original draft and inspection command,
fences retries, and persists that fence before starting the CLI. Start has a thirty-second client
deadline; expiry is an unknown outcome, never permission to create another session. Check original
start reads its exact operation; a confirmed result opens that returned unit with the original text
still unsent. It never resumes input automatically. If the operation ID is missing, operation ls
and the sidebar remain the recovery path without guessing which unit belongs to the request.
An exact original start operation in failed/cancelled state with not_attempted outcome releases
the draft for editing and explicit retry without starting automatically. Failure alone does not.

First Send freezes placement and runs unnamed `start --role K --idle --host H [--runtime R] --cwd D`
with explicit model flags. It selects the returned address and immediately requests
`send UNIT --text T --queue --launch-id LAUNCH` when immutable unit and launch IDs are available;
older services retain name targeting. The service atomically fences launch changes at queue admission.
The service owns input readiness. Neither a transcript, roster nor an
app-side ready wait is required. New is released after start, before send completion. A leading
slash starts the unit and retains the command for a second Send once command discovery completes.

The local submission record is distinct from the editable next draft and from native transcript
events. It preserves exact text, attachments, local message identity and returned operation/queue
IDs before requesting input. Internal phases distinguish requesting acceptance, accepted/queued,
input attempted, delivered, unknown and not sent. Concise labels show Sending, Queued, Sent,
Checking delivery or Delivery uncertain. A local request is never rendered as a native user
message. Startup activity, expected session IDs and arbitrary transcript events cannot confirm it.
A confirmed pre-acceptance failure restores the original draft only if no newer edits exist; otherwise its separate
record retains the original text and attachments. Confirmed pre-acceptance retries preserve the
local message identity. The public CLI has no caller-supplied idempotency key: accepted or unknown
operations are inspected, never retried with a new key.
Successful acceptance also retains the returned operation ID. Inspection accepts a confirmed
cancellation of that exact send operation and message; disappearance from a queue alone never
proves cancellation. Cancellation retires the local progress without restoring or replaying input.

⇧⌘J or the toolbar's Terminal segment on a draft means Start in Terminal: start using the current choices, attach explicitly, and keep any typed text in that unit's Chat draft without pasting it. A launched session keeps its original placement; a requested change offers a separate local New conversation. Native sends and observed terminal submit/paste lock placement; startup activity and screen-tail text never mark submission. Existing/relaunched sessions remain immutable except model/effort/context through `set`. Programmatic read-only Chat and explicit Take over remain unchanged.

Missing first transcripts show a neutral waiting notice while preserving the composer. Authentic native
binding is retained across reopening; disappearance after binding remains a source/read error.
One follower owns the initial tail and live stream; the native follower waits through missing first history.
Binding/reset, explicit reconnect, visibility changes and an actual host reconnection can reopen it;
ordinary status frames never respawn it. A missing feed row retains the selected unit and draft,
but cannot authorize another send. Session/runtime/launch projection changes clear stale history.
Expected session identity is not native binding; a transcript with a conflicting identity is refused.
Read cancellation stops owned processes on selection, host/draft changes, hiding and shutdown.
No transcript timer or optimistic history entry is used.
The parser admits one chunk at a time and coalesces main-thread delivery into at most 400 pending
frames and 8 MiB. Overflow closes the owned reader and shows explicit reconnect recovery, without
changing any input outcome or retrying input. Deferred frames during a tail read are also bounded.

New's menu and kind chip offer Orchestrator, Agent and Lane. Every kind, including Lane, opens the same composer and chips; first Send creates a plain idle session of that kind. Lane also retains inline framework role/reference validation and the separate explicit Start lane action, which dispatches `lane ROLE [REF] --host H` using framework workspace policy. Nothing launches on New or chip edits. Frameworks with no lane roles explain this inline. Explorer's New Agent Here opens a prefilled local agent draft.

Failures keep the CLI message, hint and copyable attempted command inline. Retry and alternate host/runtime choices preserve the text. A `no_capacity` failure also offers Raise Limit…, which opens Settings → Hosts; the alternate-host choice only names a host that accepts the session kind and reports a free slot. Progress and failures remain bounded within the detail viewport. Attachments are available after creation.

The pending draft has its own selection identity. A launched unit keeps its unit identity even
when an older full frame temporarily omits its row; it never becomes a pane or loses Chat because
of feed timing. Its last observed composition permissions preserve the composer during that gap,
but another Send requires a fresh live unit row. The pending composer uses the finite detail viewport, with a separately bounded
scrolling chip/error area. A late first-send failure records recovery on the original unit while
preserving newer text typed there or in another selected session. An unknown first-send outcome
blocks resubmission until resolved; fresh frames cannot turn it into a successful send.

---

## 13. Command palette and shortcuts

`Shortcuts.swift` owns action titles, chords, scopes, digit ranges and intentional no-key reasons.
Menus, context-menu caps, `Shortcuts.help` tooltips, palette commands and the searchable ⌘/ sheet
read this catalog. Frequent actions have a key; infrequent settings and destructive removal use
Tab to reach the labeled control and Space to activate it. No additional global key is needed for
individual model, theme, permission or host choices. Their controls retain native field/menu keys.

⌘K searches units, decisions, create actions, conversation commands, hosts and history (history only
when searched), with ranked matching. A value matching a framework lane role's `ref.pattern` offers
that role's create action. Stop and Close to History run immediately. Return runs; Command Return
runs and keeps the palette open. Up/Down select, Command Up/Down jump, Esc or Command Period close.

| Action | Key | Discoverable in |
|---|---|---|
| Search commands / keyboard reference / Settings | ⌘K / ⌘/ / ⌘, | Go, Help, app menus; toolbar; palette |
| New orchestrator / agent / lane | ⌘N (also ⇧⌘N) / ⌥⌘N / ⌃⌘N | File; New tooltip; palette |
| Add machine | ⌥⇧⌘N | File; Settings; palette |
| Composer commands | `/` at message start; ↑/↓ navigate; Tab or Return complete; Esc closes | Composer popup; Conversation shortcut reference |
| Focus composer | ⇧⌘L | Go; palette; opens Chat when in Terminal |
| Send / new line | Return in composer or ⌘Return / ⇧Return | Composer tooltip; palette; reference |
| Switch Chat / Terminal | ⇧⌘J | View; mode tooltip; palette |
| Jump to latest / page earlier history | ⌥⇧⌘↓ / ⌥⇧⌘↑ | Go; button tooltips; palette |
| Expand/collapse selected tool | ⌃⌘L; Space on focused header | View; tool tooltip; palette |
| Copy last assistant reply | ⌃⇧⌘C | Edit; palette; copies the last loaded assistant text |
| Next / previous editable session chip | ⇧⌘] / ⇧⌘[ | Go; chip tooltips; palette |
| Approval option | 1–9 outside text fields, visible card only | Card; reference; card routing owned by approval UI |
| Interrupt turn | ⌃⇧⌘. | Composer Interrupt tooltip/keycap; Conversation shortcuts; yields to Terminal, sidebar, sheets, slash-popup Escape |
| Stop unit | ⌃⌘. | Visible cap on toolbar, unit/context menus and palette; immediate; works from composer |
| Explorer | ⇧⌘E | View; toolbar tooltip; palette |
| Previous / next unit | ⌥⌘↑ / ⌥⌘↓ | Go; palette |
| Open unit 1–9 / select host 1–7 | ⌘1–9 / ⌥⌘1–7 | Go; unit number overlay; reference |
| Find / focus list / focus detail | ⌘F / ⌥⌘← / ⌥⌘→ | Go; contextual Chat find or sidebar filter; Terminal owns ⌘F |
| Find next / previous / close | ⌘G / ⇧⌘G / Esc | Edit; Conversation reference; find scope, yields to composer |
| Search conversations | ⇧⌘F | Edit; native all-host history search sheet |
| Open terminal / details | Return or ⌘O / Space or ⌘I in list | Unit; row context menu; palette |
| Model & context / refresh / auto nudges | ⌥⌘, / ⌥⌘R / ⌥⌘A | Unit; row context menu; palette |
| Restart / rename / move | ⌃⌘R / ⇧⌘R / ⇧⌘M | Unit; context menu; palette |
| Close to History | ⌘Delete | Visible cap in Unit, unit/context menus and palette; immediate; outside text fields |
| Forget history | ⌘Delete, twice, list only | History menu; permanent removal keeps confirmation |
| Permissions / host defaults / Doctor | ⌥⌘P / ⌥⇧⌘, / ⇧⌘D | Host; context menu; palette |
| Reap / evacuate | ⌥⌘Delete / ⌥⌘E | Host; context menu; palette |
| Next / previous decision / accept all | ⌥⌘J / ⌥⇧⌘J / ⇧⌘A | Needs You; palette |
| Accept recommendation / alternative | ⌘Return / 1–9 outside fields | Focused Needs You card; reference |
| Reconnect / close detail / close window | ⌘R / ⌘W / ⇧⌘W | View, File; palette |
| Show/hide detail | ⌃⌘T | View; palette; reopens last unit |
| Explorer open / insert path / copy path | ⌘O or Return / ⌘Return / ⌘C, Explorer focused | Explorer context menu |
| Explorer reveal in Finder / hidden files / unit folder | ⇧⌘R / ⇧⌘. / ⌃⌘O, Explorer focused | Context menu or Explorer options tooltip |
| Settings pane / sheet segment | ⌘1–5 / ⌘1–4 in owning window | Settings rail; segmented control caps |
| Sheet primary / cancel / next field | ⌘Return / Esc or ⌘. / Tab (⇧Tab back) | Footer; field order; reference |
| Copy offered command / Doctor report | ⇧⌘C / ⌥⇧⌘C | Error/check tooltip; Doctor footer |
| Undo last action | ⌘Z, while its toast is visible (30 seconds) | Edit; Restart / Bring back toast; palette; permission undo yields to fields |
| Take tour / next / back / close | ⌘T / Return or → / ← / Esc | Help; palette; coach controls |
| Zoom In / Zoom Out / Actual Size (whole app) | ⌘+ or ⌘= / ⌘− / ⌘0 | View; reference; Appearance |
| Appearance System / Light / Dark | ⌃⌘1 / ⌃⌘2 / ⌃⌘3 | View › Appearance; palette |
| Toggle sidebar / full screen / minimize / hide | ⌃⌘S / ⌃⌘F / ⌘M / ⌘H | Native View, Window and app menus |
| Quit | Hold ⌘Q for one second | App menu; tap HUD; General setting |

The tool command acts on the header last clicked or keyboard-focused; before selection it targets the
last loaded tool. Session-chip keys open the adjacent editable chooser and skip immutable choices.
Return sends only after IME composition finishes; Shift Return remains native multiline editing.
Unit-number shortcuts select by visible sidebar position. Previous and next unit step from the
displayed row key synchronously, including while action metadata or panel callbacks lag, and wrap
across visible hosts. Selection and detail move together before the next key is handled.
When the displayed unit is inside a collapsed host or parent, unit navigation first reveals that
host and the unit's ancestors so the current row participates in the same visible order.

The conflict audit expands digit ranges and checks each active scope and all menu equivalents.
Chat shares Command Return with list Send Message and Explorer Insert Path through focus routing,
with only Send Message binding it in the menu bar. Approval digits remain plain text in the composer.
Text movement, selection, undo, copy/paste and Emacs keys belong to fields. ⌘. only cancels.

Terminal focus has an explicit catalog allowlist for app navigation (search, Settings, new, close,
reconnect, mode/Explorer toggles, focus and unit/host navigation, tour, appearance and zoom). App zoom scales DesignSystem type and spacing, including chat, sidebar,
composer and terminal font, from 80% to 140% in 10% steps. Actual Size restores 100%; the level
persists across launches. It works in fields, sheets, palette and Settings as well as the main window.
The router consumes each zoom key once; Ghostty font bindings are unbound and its existing surface
receives the shared font size without reconnecting. Ghostty owns copy/paste. Every other key passes through, including Esc, digits, Control C/R,
Command Period, Stop and tool/history/session-chip keys. List actions are disabled in menus while
Terminal or Explorer has focus. System shortcuts such as ⌘Space, ⌘Tab, ⌥⌘8 and ⌥⌘T stay reserved.

`ShellShortcutTests` covers coverage, short labels, expanded conflicts, menu uniqueness, reserved
keys, discoverability and scope. `Tests/test_shortcuts.py` compiles the production catalog into a
standalone contract harness on hosts without XCTest. `Tests/test_menu.py` verifies native menus and
mock keyboard dispatch with disposable preferences; neither starts a runtime.

---

Stop and Close share `UnitActions` across buttons, menus, palette and keyboard. The toast owns its undo: dismissing, expiring or replacing it removes ⌘Z recovery. While a Stop/Close toast is visible, ⌘Z runs that recovery even from the composer or Terminal; dismiss it to return ⌘Z to its focused editor. Permission undo still yields to editors. Stop undo calls `restart <unit>` on the original host; Close undo calls `history resume <returned-history-id>` on that host. The shortcuts sheet explains immediate actions and toast recovery. Forget and Accept All retain their separate confirmation.

## 14. Notifications

`UNUserNotificationCenter`, re-checking permission on each post. The first launch asks macOS for permission once. Every popup carries Airship's name and icon and opens its unit or decision when clicked. The app never posts through `osascript`: if notifications aren't allowed, events stay in Needs You and Settings › General offers Enable (or Open System Settings once denied).

**Host events.** Most notifications come from `events[]` in each host frame (`cli.md` §9.2). The event's `type`, `level` and `key` are defined in `tmux-and-decisions.md` §5.1; the app never re-grades them. It posts each event whose `seq` is newer than the last one it saw for that host: `decision`, `blocked` (urgent), `exited`, `restart_giveup` (urgent), `stop_failure`, `move` (`frozen` urgent and time-sensitive; `rolled_back` and `release_pending` normal; `moved` quiet), `refreshed`/`refresh_giveup`, `framework`, `framework_error`, `permission_changed`. Quiet events show in the list without sound.

**App-only notifications** (derived from status; no host writes them):

| Event | Level | Dedupe key |
|---|---|---|
| Host unreachable > 30 s, or memory < 15 % | normal | per host, until it recovers |
| Lane finished (done/failed) | quiet | `(host, unit, started)` |
| Evacuate offer | normal | trigger + 30 min |

- The last seen `seq` per host and the app-only dedupe keys are persisted in `~/Library/Application Support/Airship/notified.json`, so a relaunch doesn't re-notify.
- **Dock badge:** open decisions plus blocked units, or `!` when a host is unhealthy.
- Clicking a notification focuses the row and opens its terminal or card.

---

## 15. Settings window

| Pane | Contents |
|---|---|
| General | CLI path and version; "Open at login" (off by default); "Hold ⌘Q to quit" (on by default); "Host the tmux server from Airship.app" (§11.2); notification permission state, with "Open System Settings" |
| Hosts | Table: id, label, ssh, reachability, permission badge, version. Add… (§5.3), Remove…, Permissions… (§7), Update (`host deploy <id> --json`), Doctor (CheckList). Per host, Sessions at once steps the slot limit (`host set <id> --slots N`, 1–64) with the live in-use count; failures stay inline with a copyable command |
| Defaults | Runtime, model and effort; one Overrides & framework disclosure contains role/host/context overrides and framework configuration (§8.1). |
| Providers | Native form: host, endpoint name/id/URL, SecureField key, wire API, manual models; test, fetch, pick and remove through CLI JSON. |
| About | App version, CLI version, `THIRD_PARTY_NOTICES` and `Terminal-Licenses.txt` |

---

## 16. Build and distribution

`app/build.sh` bundles the matching CLI and stages the app. For isolated build tests:

```sh
app_dest=$(mktemp -d)
AIRSHIP_APP_DEST="$app_dest" app/build.sh --no-open --stage "$app_dest"
```

`--stage` leaves an unsigned bundle for `app/dist/` to sign/package; without it,
the script signs and copies the bundle to `AIRSHIP_APP_DEST`. `--no-open` suppresses
relaunch. Tests always use a temporary destination and never replace an installed app.

| Env | Default | Use |
|---|---|---|
| `AIRSHIP_BUNDLE_ID` | `party.airship.app` | Bundle id; the app tmux helper uses `<id>.tmux`. |
| `AIRSHIP_APP_DEST` | `~/Applications` | Developer install destination; override for tests. |
| `AIRSHIP_APP_NAME` | `Airship` | Bundle and executable name. |
| `AIRSHIP_VERSION` | `airship.VERSION` | App version; stage mode requires the bundled CLI to match. |
| `AIRSHIP_BUILD_NUMBER` | git commit count | Numeric `CFBundleVersion`; CI uses its run number. |
| `AIRSHIP_ARCHS` | current architecture | Space-separated `arm64` / `x86_64` slices. Each builds in its own SwiftPM native scratch directory; `lipo` combines a universal executable before signing. CI verifies both slices. |
| `AIRSHIP_PYTHON` | first usable Python 3.12+ in the frozen legacy reference | Legacy zipapp build/check interpreter; this reference-only dependency is removed in Wave 5. Native app tooling requires no Python. |
| `AIRSHIP_CLI_DIST` | frozen legacy reference: `make zipapp` output, removed in Wave 5 | Native release CI passes the matching platform-native CLI artifact directory; legacy packaging is not the native build contract. |
| `MACOS_SIGN_IDENTITY`, then `AIRSHIP_SIGN_ID` | `-` (ad-hoc) | Developer signing identity. |

The bundle includes the executable, Info.plist, terminal licenses, all SwiftPM resource
bundles, the default icon and alternate icons, and
`Resources/cli/{airship.pyz,SHA256SUMS,install.sh}`. CLI checksums and version are checked
before staging completes. Developer installs use ad-hoc signing unless an identity is set;
ad-hoc privacy grants can reset on rebuild. Distribution uses Developer ID signing,
notarytool and stapling; [releasing](../releasing.md) documents credentials and CI.

The app never auto-enables login startup. The tmux helper is installed only through the
CLI's recorded `server rehost app` flow after the app is copied to Applications.

---

## 17. Icon and palette

### 17.1 Mark

The Formation mark, wordmark, lockups and six app icon variants are specified in
[the binding design system](../design/system.md#4-brand). Geometry lives in
`app/Icon/Mark.swift`; compile it together with `app/Icon/render.swift` to generate
`app/Resources/Airship.icns`, `app/Resources/AppIcons/` and the matching assets in `brand/`.
The app draws `BrandMarkShape` and `BrandLockup`; the site and README use the SVGs from
`brand/`. Light and dark appearances have dedicated assets. See `brand/README.md` for usage.

### 17.2 Palette

The light/dark tokens in [the design system](../design/system.md#21-colour) are binding.
They live in `app/Sources/Airship/DesignSystem/Tokens.swift`; every token has a dedicated
value for each appearance. The terminal follows the same appearance and tokens. Status
marks pair hue with shape; amber means attention or Full Access. Contrast checks and the
required screen/size matrix are defined in the design system.

---

## 18. Dev aids and tests

`AIRSHIP_PREVIEW_ZOOM=-2|0|4` selects 80%, 100% or 140% in mock previews without writing
preferences. Other integer levels clamp to that range. Pass the environment variable through
`Preview/render-all.sh` to render each zoom level.

| Env | Effect |
|---|---|
| `AIRSHIP_PREVIEW_CONTRAST=high` | Native accessibility Aqua/Dark Aqua appearance and SwiftUI increased contrast, without changing OS settings. |
| `AIRSHIP_PREVIEW_TRACE=1` | JSON sidecar with effective appearance, tour state and mock calls. |
| `AIRSHIP_MOCK=1` | No CLI spawn. The feed plays back `Fixtures/status.jsonl`; on-demand reads come from `Fixtures/<command>.json`; actions return `ok`. |
| `AIRSHIP_PREVIEW=1`, `AIRSHIP_PREVIEW_SCREEN=<name>`, `AIRSHIP_SNAPSHOT=<png>` | render one screen in a borderless window, snapshot it and exit (`PreviewWindow.swift`) |
| `AIRSHIP_PREVIEW_LIST=1` | print `name	kind	note` for every screen and exit; `Preview/render-all.sh` reads this |
| `AIRSHIP_APPEARANCE=light\|dark\|system`, `AIRSHIP_SIZE=small\|default\|large`, `AIRSHIP_WIDTH`, `AIRSHIP_HEIGHT`, `AIRSHIP_SNAPSHOT_DELAY=<s>` | appearance and window size; `AIRSHIP_SIDEBAR_WIDTH` / `AIRSHIP_PREVIEW_HEIGHT` are accepted as the older names |
| `AIRSHIP_KEYS="cmd+k,down,return"` | key playback into the rendered window |
| `AIRSHIP_TERM=1`, `AIRSHIP_PALETTE=<query>`, `AIRSHIP_SHORTCUTS=1`, `AIRSHIP_NUMBERS=1`, `AIRSHIP_DRAG=<host>:<unit>`, `AIRSHIP_MOVESHEET=1`, `AIRSHIP_EVACUATE_OFFER="<reason>"`, `AIRSHIP_PERMSHEET=<host>` | older switches; each maps onto a screen name below |
| `AIRSHIP_FIRSTRUN=<1-5>` | first-run gate override in `Store.launch` (the `setup-*` screens set the same state) |
| `AIRSHIP_THEME=<id>` | Force a curated theme for chrome and terminal; an explicit preset also chooses the native light/dark appearance. |
| `AIRSHIP_THEME_AUDIT=1` with `AIRSHIP_PREVIEW=1` | Validate all ten palettes (complete chrome, sixteen ANSI colours, AA text/button contrast) and exit; no window or runtime is needed. |
| `AIRSHIP_EXPLORER=1` | start with the Explorer open (§11.3) |

**Preview screens** (`AIRSHIP_PREVIEW_SCREEN`). Window screens render the whole window (title bar, toolbar, sidebar and detail) at 820×540 (`small`), 1180×760 (`default`) or 1440×1000 (`large`), drawn as the active window using the chosen theme regardless of the rendering Mac's accent. Sheets, Settings and pages render at their natural size; sheets at `large` are staged over the main window on a scrim. `AIRSHIP_WIDTH` / `AIRSHIP_HEIGHT` pin any screen; `AIRSHIP_SIDEBAR_HIDDEN=1` starts with the sidebar hidden.

| Screen | Kind | Shows |
|---|---|---|
| `main`, `decisions`, `main-numbers`, `main-stale`, `main-evacuate`, `main-drag`, `search`, `main-selected` | window | Needs You beside the sidebar; the second decision selected (its card answers ⌘⏎); ⌘ held; feed down; the evacuate offer; a unit being dragged; the sidebar search narrowing everything; ↓ ↓ through the router selecting a unit and showing its terminal |
| `moves`, `history`, `empty`, `all-clear`, `toast`, `toast-error` | window | the Moves table; the History table; nothing running; nothing needs you; success toast; error toast with hint and command |
| `moves-empty`, `history-empty`, `search-empty` | window | empty Moves; empty History; no matching sidebar or detail items, using the shared centered empty state |
| `setup-python`, `setup-location`, `setup-cli`, `setup-update`, `setup-tmux`, `setup-init` | window | the first-run states (Python missing, app outside Applications, CLI missing, CLI too old, tmux missing, init pending) |
| `session-fresh`, `session-popover`, `session-running`, `session-failure`, `session-lane` | window | expanded fresh session; runtime chooser; collapsed Codex session; inline failure with retries; compact lane choices |
| `terminal`, `terminal-explorer`, `chat-explorer`, `explorer-drop`, `explorer-upload`, `explorer-failure`, `sidebar-hidden`, `terminal-ended` | window | a unit's terminal with its toolbar actions; Explorer in Terminal and Chat on a synthetic project under the throwaway HOME; file-drop highlight, upload progress and failure recovery; the sidebar hidden; the terminal after attach ended |
| `palette`, `palette-query`, `palette-empty` | window | ⌘K with an empty query, a ranked query, no matches |
| `shortcuts`, `permissions`, `permissions-unattended`, `models-unit` | sheet | ⌘/ reference; Permissions (Asks first host; Full Access host); Model & context for a unit (host defaults live in Settings → Defaults) |
| `add-host`, `add-host-codex`, `add-host-manual`, `add-host-copied`, `add-host-working`, `add-host-error`, `add-host-health` | sheet | Agent setup, both runtimes, manual, copied, busy, error and live health |
| `host-approval`, `chat-host-approval` | page/window | Machine proposal checks and approval in the conversation |
| `move-preflight`, `move-progress`, `move-failure`, `evacuate` | sheet | Move sheet with the preflight report; move details of a running move; details of a frozen move; Evacuate |
| `send`, `rename`, `adopt`, `remove-host`, `bring-back`, `checks` | sheet | Send message; Rename; Adopt as orchestrator; Remove a machine; confirm a frozen move's rollback; Doctor checks |
| `settings-general`, `settings-appearance`, `settings-appearance-sync`, `settings-hosts`, `settings-defaults`, `settings-overrides`, `settings-about` | settings | each Settings pane |
| `theme-<id>-main`, `theme-<id>-terminal` | window | inbox and Ghostty terminal in each theme below; these are listed automatically |
| `controls-states`, `main-hover`, `main-collapsed`, `sidebar-long-labels`, `theme-live`, `palette-themes` | page/window | forced rest/hover/press/disabled/keyboard states; sidebar hover; collapsed hosts and long host labels with visible permissions; live recolouring of an existing terminal; searchable theme commands |
| `quit-hud` | page | the Hold ⌘Q to Quit HUD mid-hold (system.md §3.19), on `raised` since the blur can't be snapshotted |
| `icon-picker`, `design-system`, `states` | page | the app icon picker; every token and component (`DesignSystem/Gallery.swift`); error, empty and loading blocks |

`Preview/render-all.sh <dir>` renders every screen × light/dark × small/large into `<dir>/<screen>-<appearance>-<size>.png` (`--screens`, `--appearances`, `--sizes`, `--contrasts normal,high`, `--jobs`, `--delay`, `--no-build` narrow or speed it up). Each capture uses a throwaway `HOME`; preview theme preferences are in memory and never persist. It starts no CLI, tmux server or agent. Builds use `nice -n 10` and `-j 4`. `--themes all` or `--themes id,id` defaults to the `main,terminal` screens and adds the theme id to each filename. An externally supplied `AIRSHIP_THEME` also applies to any ordinary screen. Explicit themes keep their authored appearance even when `--appearances` contains both values.

Theme ids: `airship-dark`, `airship-light`, `midnight`, `graphite`, `velvet`, `fjord`, `solar-dark`, `solar-light`, `grove`, `cyber-wave`. These are original MIT palettes: familiar colour families, with complete chrome and terminal tokens. Settings › Appearance shows a grid of miniature sidebar/card/terminal previews, applies choices live and stores them in `theme`. First launch selects neutral Airship Dark with OS sync off. Saved choices are retained. Sync with OS uses independently stored `lightTheme` / `darkTheme` ids. Existing Appearance shortcuts and the View › Appearance menu remain; they return to the configured pair. View › Theme and ⌘K “Theme: <name>” select the same presets.

```sh
cd app
nice -n 10 swift build -j 4
Preview/render-all.sh --no-build --themes all --appearances light,dark --sizes small,large ../.renders/themes
Preview/render-all.sh --no-build --screens settings-appearance,controls-states,main-collapsed,theme-live ../.renders/review
AIRSHIP_THEME=cyber-wave Preview/render-all.sh --no-build --screens main,terminal ../.renders/cyber
```


- **Fixtures** are synthetic. They are generated by the e2e harness from real CLI output (`testing.md`), use neutral hosts and paths, and cover every activity, every permission mode, and every move state.
- **Pure tests** (`swift test`, CI-safe):
  - decoding with every field missing;
  - the fuzzy-match scoring;
  - CheckList grouping;
  - `Decision.isRecommended`;
  - the argv builders (move, permissions, models, session launch);
  - the Explorer's listing, ancestor expansion, drop-path escaping and per-host recent folders;
  - the hold-to-quit state (only plain ⌘Q, repeats swallowed, letting go cancels);
  - the answer queue;
  - notification dedupe keys;
  - palette contrast.
- `TerminalClipboardTests` stays as a GUI-only leg.

---

## 19. Source files: keep, rewrite, cut

The predecessor's sources (`app/Sources/<P>`, written with the `<P>` placeholder convention of `porting-map.md` §0) become `app/Sources/Airship`. The package, product and target are named `Airship`, keeping the `libghostty-spm` exact pin. This table is authoritative for the Swift file layout; `porting-map.md` §6 lists the predecessor's key types per file.

| Source file | Verdict | Airship file | Change |
|---|---|---|---|
| `<P>App.swift` | keep | AirshipApp.swift | Rename. Login item becomes opt-in. Add the first-run gate (§4) and wake handling (§2.6). Keep the full-screen enabler. |
| Shell.swift | rewrite | CLI.swift | `CLI.run(_ args:[String], host:String?, timeout:) async -> Envelope` and `CLI.spawnDetached(args, log:)`. Remove the ssh and ControlMaster code. |
| (new) | new | Feed.swift | The status watch process: JSONL decode, per-host hash diff, stdin `refresh`, backoff, interval switching (§2.2). |
| Store.swift | rewrite | Store.swift | State from the Feed. Actions via `CLI.run`. Health and badge logic kept. Removed: external-terminal launchers, the dev-repo opener, the `gh pr list` loop, the usage loop, the labels map and the local tmux paths. |
| Model.swift | rewrite | Model.swift | Decodable `airship/v1`: envelope, host, unit, other, decision, blocked, history, move, permissions, tmux, framework chips, checks. All optional. |
| Activity.swift | keep | Activity.swift | Add `starting` and `moving`, drop the old-host fallbacks, use the new palette tokens. |
| PanelView.swift | rewrite | Sidebar.swift, DetailPanes.swift | The native shell: a `.sidebar` `List` (pages, host sections from inventory with the permission mode, one-line unit rows nested by `parent`, other panes) and the detail pages (Needs You inbox, Moves and History tables, empty states). |
| DecisionsView.swift | keep | DecisionsView.swift | `answer … --operator`, asker label, moving state with the answer queue. Add `DialogCard` (§6.3). |
| (new) | new | UnitSheets.swift | Adopt-as-orchestrator, Send and Rename sheets (pane rows live in Sidebar.swift). |
| (new) | new | PermissionsSheet.swift | §7: badge, sheet, typed confirmation, undo toast. |
| (new) | new | ModelPickers.swift | §8: Settings → Defaults, chip popover, unit popover. |
| NewLaneView.swift | rewrite | SessionLaunch.swift, SessionBar.swift | Local draft configuration, captured launch ownership, inline chips and lane choices (§12). |
| LocalSessions.swift | cut | — | Local agents are ordinary units on the local host. History lives in the CLI. Keep only the runtime enum, folded into SessionLaunch. |
| Moves.swift | keep UI, rewrite plumbing | Moves.swift | Drag and drop, MoveSheet, MoveBadge, Moves strip, EvacuateBanner, and the evacuate offer (the predecessor's `PowerWatch` type). Uses `move check --to all`, `move … --detach`, `move show`, `move resume`, `move rollback --dest-down`. The host alias map is replaced by inventory. |
| (new) | new | CheckList.swift | Shared checks renderer (§10). |
| (new) | new | Onboarding.swift | First-run states and the Add host sheet (§4, §5.3). |
| (new) | new | SettingsView.swift | §15. |
| TerminalPane.swift | keep | TerminalPane.swift | Command becomes `<cli> attach <host>:<id>`, wrapped with the exit file. Remove third-party app references. |
| TmuxHost.swift | keep, generalize | TmuxHost.swift | Label `<AIRSHIP_BUNDLE_ID>.tmux`, socket `airship`, logs under `~/Library/Logs/Airship`. Rehost via the CLI. No spin loop when tmux is missing. |
| Notifier.swift | keep | Notifier.swift | Policy and persisted dedupe (§14). |
| DesignSystem/Tokens.swift | keep | DesignSystem/Tokens.swift | Binding light/dark tokens (§17.2; design system §2). |
| DesignSystem/* | keep | DesignSystem/ | Shared controls, states, marks, info affordances, sheets and icon picker; no stock controls outside the documented native-menu exceptions. |
| CLIInstall.swift | keep | CLIInstall.swift | Locate Python, verify and install the bundled CLI through the recorded installer flow. |
| PreviewWindow.swift | keep | PreviewWindow.swift | `AIRSHIP_*` env, new sheet and state renders. |
| Shortcuts.swift | keep | Shortcuts.swift | Rename. Session order from units. Rename always goes through `airship rename`. |
| CommandPalette.swift | keep, rework | CommandPalette.swift | Role entries from `framework describe`. Adopt, Permissions and Move entries. |
| Usage.swift | cut | — | Plan usage is cut. |
| Tests/…/TerminalClipboardTests.swift | keep | Tests/AirshipTests/ | Plus the pure tests (§18). |
| Package.swift | keep | Package.swift | Rename to Airship. Same Ghostty pin. |
| build.sh | rewrite | build.sh | §16. |
| Icon/*, Resources/*.icns | cut | Icon/Mark.swift, Icon/render.swift, Resources/Airship.icns, Resources/AppIcons/ | Formation mark and alternate icons; design system §4. |
| Fixtures/*.json | cut | Fixtures/ | Regenerated synthetic fixtures (§18). |
| AGENTS.md, CLAUDE.md | rewrite | app/AGENTS.md, app/CLAUDE.md (`@AGENTS.md`) | Describe this spec's files, design language, notification policy, build and dev aids. |

### In-app tour and self-test

Help › Take the Tour, ⌘T, palette and empty-state actions show six theme-aware coach marks anchored to Needs You/sidebar, New, ⌘K, terminal, Details/Explorer, and Settings › Appearance. Back, Next, Skip and Esc are available; Return/→ advance and ← goes back. No CLI command or runtime is needed. With zero units, a labeled example spotlights the empty detail area; it never enters the store. Offer once after first setup via a modeless invitation. Restore window/tab, palette, sidebar visibility and keyboard focus after dismissal. All existing shell shortcuts remain.

The CLI smoke test is reachable only as General › Run self-test. It calls `airship tour --runtime stub --json`, explains the two-slot requirement, and displays each returned result inline with duration/detail. Partial failure results, failure hint and a copyable command remain available. The framework list is loaded only when the Defaults disclosure opens.

Additional preview screens: `tour-sidebar`, `tour-new`, `tour-palette`, `tour-terminal`, `tour-details`, `tour-appearance`, `tour-invitation`, `tour-live-terminal`, `settings-self-test`. High contrast captures have a `-high.png` suffix. Each custom control exposes a visible increased-contrast boundary. Sidebar content has an explicit positive safe-area gap below the toolbar; native search stays 28 pt high at 13 pt with comfortable insets, matching the selection-pill width. Navigation is text-only; status is a single dot, counts share one right-aligned column and disclosure buttons trail. Headers, toolbar and sheets have no subtitles. See the binding design system for precise tokens and geometry.


## 20. Native conversations

Selecting a managed unit opens Chat by default. The unified toolbar offers Chat / Terminal
and ⇧⌘J switches modes through the shared shortcut table. Other panes open Terminal. Units without
a runtime transcript keep Chat visible with a reason and an Open Terminal action; a fresh idle
session keeps its empty composer.
Terminal mode retains the existing Ghostty input, clipboard, drops, zoom, attachment and Explorer.
Entering Terminal closes Chat synchronously and invalidates outstanding dialog reads. Chat reads cannot
reopen while Terminal is selected. Switching modes preserves the per-unit Chat draft and never sends
text or copies a pending terminal prompt into Chat; the running TUI retains its own input.

`Transcript.swift` is the additional streaming process boundary beside CLI and Feed. A visible chat
reads `transcript <unit> --tail 200 --host H --json`, then follows with `--follow`. Only one follower
exists. Switch, close, hidden/locked window and shutdown end it, close stdin, clear pipe handlers and
terminate the process. EOF clears the handler regardless of generation. Reopening reads a fresh tail;
there is no transcript polling timer and mock mode never spawns a follower. The owned initial read has a 30 s deadline; closing during that read ends its process too. Reset frames discard the old list and reopen the follower on the new session.
Failures retain the message, hint, copyable command and a reconnect/retry action.

User text is right-aligned on a neutral bubble. Assistant markdown is prepared by event id and content,
with headings, inline emphasis/code/links, lists and fenced code with Copy. Thinking is collapsed.
Tools occupy one disclosure row with category, title and textual status; edit output uses unified diff
add/remove colors. Notices divide the conversation quietly. A multi-line or long notice, such as a compaction summary, collapses to one divider pill ("Summary of earlier conversation" or its first line) that opens the full Markdown in an inset card; find matches open it. A repeated id replaces its row.

`LazyVStack` lays out only visible rows. `ChatHistory` retains at most 400 events and their prepared
markdown/diff data. Initial reads retain the tail before preparing; duplicate events do no markdown work.
The transcript queue freezes each delivery batch before dispatching it to the main actor, which
never synchronously waits for that queue. One delivery remains scheduled until its asynchronous
acknowledgment; pending and in-flight records share the 400-record/8 MiB delivery limits. Stop
cancels a queued delivery, and overflow replaces queued history with an explicit resync failure.
A full live window reloads a fresh 200-event tail to keep the CLI’s opaque earlier cursor valid.
Scroll-up pauses insertion at the reading position, exposes Jump to latest and pages 100 earlier events
with `--before`; paging evicts the far end. Jump reloads the tail. No archive of rendered rows is retained.

The native multiline composer sends on Return, inserts a newline on Shift Return and preserves IME
composition. It uses the existing `send <unit> --text T` ready gate and preserves drafts on failure.
The composer grows with its lines up to 144 pt or 30% of the detail height, then scrolls internally;
the transcript keeps a minimum height and resolves its tail or reading position when its viewport resizes.
Input captures the current launch and conversation binding synchronously before sending.
SessionBar’s kind/runtime/host/folder/model chips live in the footer: local choices before launch,
separate New conversation recovery for launched placement changes, and model/effort/context through
`set` after submission. Feed activity draws a quiet Working indicator; the composer shows Interrupt with its catalog keycap. Stop remains in unit controls.
`interrupt <unit>` interrupts the current turn without ending the session. Feed blocked state triggers `dialog`; the inline card uses the
existing fingerprint-checked choose path. The title is the question, with a quiet context caption;
full-width 28 pt answer rows show compact 1–9 keycaps and single-line labels, wrapping only when needed, with full text in help. The
recommended or first answer is primary, negative answers use destructive text, and Open Terminal
is a separate secondary link. The approval/error region scrolls when space is short, keeping the
composer pinned. There is no newline hint caption below it; Send’s tooltip explains Shift Return.
The catalog’s Dialog choices scope defines 1–9, ↑/↓, Return and Escape to focus the composer.
Text fields, sidebar, sheets and Terminal keep their own input. Trust opens Terminal; login offers native sign-in with a Terminal fallback.

Preview screens: `chat-browsing`, `chat-long`, `chat-diff`, `chat-dialog`, `chat-dialog-many` (nine choices),
`chat-dialog-terminal` (trust), `chat-error`, `chat-working`, `chat-empty`, `chat-terminal`.
Use the standard `--contrasts normal,high` matrix. Synthetic transcript envelopes, JSONL updates,
earlier pages and a 5,000-event fixture are generated by `Fixtures/generate.py`. `TranscriptTests`
cover bounded preparation, replacement and follower shutdown; `Tests/TranscriptHarness.swift` provides
standalone process/performance coverage where XCTest is unavailable.

Opaque transcript cursor/id values are passed as values even when they begin with a dash. The full
read accepts either a one-event page or a direct event envelope. Status-only tool changes reuse
prepared markdown and diff lines; only changed source text is parsed again. On process exit the
follower waits for stdout EOF before reporting completion, so a final reset/result cannot be dropped.

A fresh idle session with no transcript file keeps its composer quiet if follow ends; a successful
first send reconnects the follower. Sending waits until the initial transcript read is complete.


## 21. Plan usage

A persistent sidebar-footer Usage button shows the highest fresh percentage on a reachable
host and an amber attention dot at 90 percent or higher, labeled partial when other limits are
unknown. Unknown and stale/reset-passed data
never imply spare capacity. Opening it shows a compact popover anchored to the button (Esc or
a click outside closes it; the rest of the app stays usable), grouped by host and runtime
account, with plan labels, native linear progress, relative reset countdowns, absolute reset
and observation times, and a disclosure listing token spend per retained session. Host totals
are explicitly partial when any session total is missing. The view reads optional `usage` from
the existing status feed; it spawns no process and never reads runtime files. Unreachable host
snapshots are stale. Preview fixtures: `usage-healthy`, `usage-near-limit`, `usage-exhausted`,
`usage-unknown`, `usage-reset-passed`, `usage-stale`. Visual rendering remains a separate check.

Managed Claude sessions now feed the same Usage sheet with five-hour and weekly quota data
collected by their per-unit statusline wrapper. The six usage fixtures include Claude plan
windows as well as Codex windows; account and plan stay unknown where the native payload
omits them. No app process or runtime-file access is added.

## 22. Runtime accounts

Setup/onboarding, Machine health and Settings → Hosts show each runtime's sign-in state
on the selected machine. Login-blocked cards in Needs You and Chat, and the terminal's
login notice, use the same `RuntimeSignInView` and store model. Sign in calls
`runtimes sign-in RUNTIME --host ID --json`; reads use `runtimes sign-in-status`.
The app opens the classified official browser URL, shows a selectable device code with
Copy code, and offers Open Browser and Copy URL. Claude also offers a browser return-code
field and Continue; submission clears that field and never places its value in a copied
recovery command. Cancel addresses the current attempt. Existing Open Terminal remains.
After successful sign-in a managed login-blocked session offers Restart session to resume
its conversation with the account; nothing restarts automatically.

While an attempt is visible the view polls status every two seconds; hiding it ends polling.
The CLI helper continues independently, so reopening can rejoin the attempt. Completion
refreshes the ordinary feed. State is shared by host/runtime across surfaces. Unknown,
missing, failed, expired and cancelled states are explicit; failures retain message, hint
and a copyable command. No app process runs a runtime or reads native credentials.
Mock starts/submissions/cancellation return before CLI mutations or browser opening.
Synthetic `app/Fixtures/sign-in-*.json` and preview screens `sign-in-signed_out`,
`sign-in-waiting`, `sign-in-signed_in`, `sign-in-failed`, `sign-in-expired`,
`sign-in-cancelled` cover both runtimes. The sign-in control uses Tab/Space and the existing
shared native window/control system; no global shortcut is assigned.

## 23. Providers

Providers Settings uses `providers ls` on the selected host. Save sends the
SecureField's value through CLI stdin, clears the field and never persists it in
preferences or command descriptions. Test performs the explicit models request;
Fetch models refreshes the host cache. Use model saves a host default with
`models use --provider`. Failures keep the CLI message, hint and a copyable command.
The session model popup groups entries by provider and preserves provider identity
when model ids coincide. Preview fixtures: `providers-empty`,
`providers-configured`, `providers-test-failed`, `providers-models-loaded`.


Runtime recovery cards use a human title and one action hint for login, folder trust, bypass
confirmation and conversation pickers. Login titles name the runtime and host; Sign in uses
that host's shared RuntimeSignIn flow. The unit's login block takes precedence over a conflicting
account check: show Sign-in required, never Signed in. Only a completed sign-in attempt observed
after this block offers Restart session, which resumes the same conversation. Keep Open Terminal
available. Raw terminal output belongs in a collapsed “Show terminal output” disclosure with
selectable monospaced text; never use a screen tail as the card title or body.

Synthetic `sidebar-narrow` covers long unit names, a remote selection in Chat and an open Explorer.
`chat-block-login`, `chat-block-login-recovered`, `chat-block-trust`, `chat-block-bypass_confirm`
and `chat-block-picker` cover recovery. Render them in both sizes and contrasts, across all themes.

The sidebar accepts its native split column's proposed width through a geometry boundary; names
compress and truncate at the tail. The detail has no fixed 440 pt minimum competing with the
Explorer's own native minimum. Keep the 220–380 pt native sidebar range, positive gutters and
List selection/keyboard behavior. The filter and rows must share a stable leading edge at narrow
window widths; do not correct overflow with negative insets or forced horizontal scroll offsets.

Recovery retains the first observed timestamp for a visible block across screen refreshes, and
resets that observation when its host, target or fingerprint changes.

### Composer commands and skills

Typing `/` at the start of a message opens a floating command list above the composer. The app
reads `unit-commands <target> --json`; it never reads runtime configuration or skill directories.
Runtime/cwd/target changes invalidate the visible catalog. Opening after 30 seconds refreshes it;
Retry calls `--refresh`. Mock mode uses only synthetic command rows and never calls a runtime.

Built-ins, skills and custom commands have group headings, a one-line description and source tags.
Matching ranks exact names, prefixes, then fuzzy subsequences while keeping discovery order for ties.
Up/Down wrap the selection and scroll it into view; Tab/Return insert `/name ` without sending.
Escape closes until the draft changes. Completion leaves native text selection, IME and Shift Return
editing intact. The argument hint is a placeholder at the insertion point and an accessibility hint.
VoiceOver labels describe each command, source and Terminal behavior; arrows announce the selection.

Send uses the existing chat send/ready gate and preserves failed drafts. Native `invocation` replaces
only the completed command prefix, so Codex skill selections become `$name` plus the unchanged
argument suffix. Terminal commands switch tabs when sent and type through the same CLI gate with `send --draft`;
the user presses Return in Terminal to open the picker. No submission retry can choose a picker option;
errors remain visible in Terminal with message, hint and copyable command. Slash inside prose never
opens this popup because neither supported runtime uses it for direct slash dispatch.

The popup is bounded by available window height, scrolls long lists, and has explicit loading, empty,
no-match and failure states. Failures show recovery text, copyable CLI argv and Retry. Preview screens:
`chat-slash-empty`, `chat-slash-filtered`, `chat-slash-long`, `chat-slash-terminal`,
`chat-slash-failure`, `chat-slash-loading`, `chat-slash-hint`. Render both sizes and contrasts and all ten themes.

Decisions and recovery share the content-sized, untruncated rows, compact keycaps/footer and
single outer approval scroller (keeping Chat visible) in [design/system.md §13](../design/system.md#13-native-conversation-surface).
Successful choices clear Chat and Needs You immediately; full feed frames reconcile blocked state and
invalidate pending dialog reads. Reads keep a matching visible card.

New resolves configuration read-only before launch; optional roster/default reads run concurrently in a separate cancellable task. Existing-chat transcript loading is independent of roster loading. Guard queued New synchronously
and seed the sidebar immediately from its result. SessionLaunch records New/config/roster/start/Chat/
first-idle timestamps for synthetic audits.
Successful Start results retain their immutable unit and launch even after the user selects another
conversation. A delayed result cannot replace a conflicting feed row, mounted owner or session
metadata. Chat and Terminal metadata share the displayed owner; optional roster callbacks lose
ownership synchronously on replacement. Original first-input receipts and completion belong to
that retained launch, independently of a reused display name. Late draft seeding preserves edits
already present in the original composer.
Recovering a lost Start response through its original operation uses that same captured unit
binding and performs no automatic Send. It seeds only the original saved draft, even when a
same-name replacement has an empty composer, attachments or pending receipts.
Launch settings remain editable in local drafts. After a native session exists, launch-setting
changes preserve the original unit, configuration and draft and offer New conversation with the
requested settings. They issue neither preflight Stop nor replacement Start: a read cannot prove
the session is still unused at the writer boundary. Explicit Stop remains a separate action.
Direct Start resolution is cancellable and must still own the pending draft before issuing Start.

Pending creation/failure has a finite viewport and vertically scrolling SessionBar; long commands
must not enlarge the split view or hide the sidebar. New closes the old follower before awaiting
launch. Fresh-session previews use empty history.

### Durable conversation drafts and queued sends

`ConversationDrafts.swift` persists local preferences per host/immutable unit, recording session identity
while carrying unsent text across refresh/new sessions. Switching units restores that unit’s
text, slash selection/dismissal and failed-send recovery. A send moves its snapshot into a persistent submission record and immediately enables the next draft; a failed send remains recoverable on its original unit after switching or relaunch.
Mock stores use memory only. Draft loading happens synchronously with selection before Send.
Admission checks the selected draft's unit and launch against the current projection before capturing
request arguments. Name reuse retains the original mounted unit and blocks sends into the replacement.
Explicit replacement selection cancels the original read tasks and follower synchronously before
changing the selected immutable unit or launch and before loading the replacement draft. Late
pages and stream callbacks cannot acquire the replacement's native binding or local input records.
The selected binding captures `unit_id`, `launch_id` and optional `conversation_revision` together.
Send captures that binding with its exact input and supplies both advertised writer fences. Missing
fields retain older-service compatibility. The revision belongs to the immutable unit and is stable
across first native-ID discovery. That discovery does not reload drafts or restart followers.
An authenticated revision change synchronously cancels old reads and clears their history before
the view opens the replacement projection. Lower-revision feed rows cannot restore the old context.
Transcript ownership fields, when present, must match before any page binds native history.
Unsent text and attachments survive a clear. Accepted and uncertain records retain their original
revision and operation identity and remain labeled as previous-conversation work with operation
inspection available. Never-attempted rows can be canceled through the host queue. Their completion cannot restore old text into the new composer;
old native receipts cannot acknowledge new-context events. No clear replays an earlier input.
Known earlier-revision uncertainty remains visible and inspectable without blocking an explicit,
independent Send in the current authenticated revision. Current, future or missing revision ownership
continues to fence Send. A new input always captures the current immutable binding; the app never
settles or reuses an earlier operation merely because another conversation can now accept input.
Chat, first input and the separate message sheet use the same local-input and queue ownership
rules. Sheet recovery prioritizes uncertainty that still fences the current binding while keeping
older operations available for inspection. Exact original-unit queue evidence may recover a
missing legacy input revision without changing its uncertain outcome or replaying input.
Edit and the palette expose Saved Drafts without a dedicated shortcut. Local unsent text and
attachments remain accessible after a background conversation moves, closes or disappears from
the feed, including after app relaunch. The user can explicitly recover one into an empty selected
Chat composer; existing destination text or attachments refuse replacement. Recovery atomically
moves only the saved local draft fields and never calls Send. Original input records, remote queue
attachment descriptors, operations and native binding remain with their source. Local file paths,
attachment IDs and line ranges remain unchanged and use normal CLI upload validation on a later
explicit Send. Public move names do not establish an immutable conversation transfer relationship;
neither app-initiated nor external moves automatically reassign local drafts or uncertain work.
Recovery of a draft with attachments requires the original host. A different host may interpret
the same path as a different file; refusal preserves the complete original text, attachments and
input receipts and leaves the destination untouched. Saved Drafts explains this host requirement.
Text-only drafts may be recovered across hosts; no file transfer or path identity is inferred.
Ambiguous legacy attempts stay in their original preference scope; original operation inspection
remains available without assigning the attempt to a replacement unit or querying its queue.
Queue completion updates its captured scope after selection changes. Rendering, mutation revisions
and admission use the newest queue snapshot. Unresolved inputs are retained; at most 100 settled
native acknowledgments or cancellations remain as local receipt records.
Queue `delivering` remains conservatively fenced but does not itself prove an external input effect.
A strictly newer `pending` row with explicit `not_attempted` evidence and a new reservation attempt
ID returns the exact accepted message and operation to queued. Message, operation and conversation
ownership must match; stale snapshots or reused release receipts cannot clear the fence. Actual
unknown effects remain inspectable and fenced. Reservation recovery never sends, duplicates or
restores accepted input into the next draft.
Delivered control rows carry an authenticated `control_receipt`, distinct from native user-event
receipts. A clear receipt must name a different nonempty session and the exact successor revision
of its original queue row. Settlement preserves the original message, operation, session and revision;
it creates no transcript event and does not count as ordinary first input. Queue acknowledgment
requires the selected original or next session/revision pair, and persists in the original unit scope
even while another conversation is selected or its transcript is absent. Malformed or contradictory
control evidence cannot settle an uncertain input. Confirmed controls join the bounded settled-input
retention set. Receipt processing never changes the selected native binding or sends another message.
The shared draft store encodes controls with the existing delivered phase and additive receipt data;
control-specific display and eligibility derive from that receipt. Older readers must still decode
all saved drafts, including unrelated unsent text and attachments.

Native Chat sends ordinary text through `send --queue`. The shared status feed’s `unit.queue`
drives `ChatQueue.swift`: 28 pt single-line rows above the composer, at most four visible before
scrolling, pending → sending → delivered. Edit uses an inline text area and explicit Save/Cancel;
remove and earlier/later controls use snapshot revisions. Conflicts retain edits, show message,
hint and copyable command, and reload the queue. Delivered messages appear through the native
transcript once; no optimistic duplicate feed events are inserted. Each sent message shows in one
place: a pending queue record stays a queue row with its edit, reorder and remove controls; once
delivery starts, the queue row leaves and the input appears at the conversation tail, showing the
latest edited text, until its native event replaces it. Unknown delivery outcomes
stay visible with Check Terminal. Interactive slash commands still use `send --draft` in Terminal.

Interrupt sits beside Send while working; ⌃⇧⌘. uses the Conversation scope and never captures
Escape, composer Return or slash-popup keys. It calls only `interrupt` through the CLI and keeps
the conversation open, showing a short feed notice on success or inline message/hint/copy command
on failure. Stop remains the separate lifecycle action in unit controls and menus.

Delivered queue ids acknowledged in the native transcript are retained in the conversation’s local
preferences, so paging, bounded history eviction and relaunch do not resurface delivered queue rows.
Acknowledgment requires the exact native event ID and session from the service receipt. Text and
host/app timestamps never identify a delivered message. Older receipts without native event IDs
remain visibly delivered instead of guessing which native event they represent.

Lifecycle commands retain the captured immutable unit selector independently of their display
label. A delayed Close response cannot close a newly selected unit. Stop undo restarts the
original unit; Close undo uses the returned archive identity and mounts only an authenticated
returned unit when the selection has remained unchanged during the request.

### File and image attachments

The native composer accepts Finder/Explorer drops, file-URL paste, PNG/TIFF clipboard images,
and a keyboard-focusable paperclip button using a native file panel. Nothing submits on drop
or paste. Chat drops create typed local draft chips; Terminal keeps its existing quoted-path
upload route. Local Send uses `send --attach` / `--attach-range`. Remote Send hashes bounded regular
source files off the UI actor, calls `upload` for the captured destination and requires a complete
path list owned by that host. It sends `--attachment` descriptors with source names, byte sizes,
kinds, SHA-256 digests and unchanged line ranges. The destination validates contents, host, range
and capabilities before accepting input. No app runtime-file reads, SSH or clipboard changes occur.

Each compact single-line chip shows the name, byte size, image thumbnail where available and
Remove. Text-file names open a line-range popover (START:END, inclusive) with Whole file and
Use range. Tab/Space reaches attach, ranges and removal; VoiceOver announces type/name/size and
unsupported state. A bounded horizontal strip preserves the text editor and footer in small
windows. Increase Contrast uses shared token boundaries in all ten themes.

`ConversationDrafts` persists attachment paths, thumbnails, line ranges and attachment failures
per host/unit alongside text. Switching and relaunch restore them. Send captures the original
attachments synchronously; completion clears only the original unchanged draft. Attachment Send
uses an indeterminate progress state and a 660-second timeout per upload or send operation.
Upload failure or malformed destination ownership prevents Send and retains every original chip,
range and text. Upload operation identity never becomes message acceptance. An explicit retry may
upload again; an unknown Send retains its input fence and inspection instead of replaying. Next
edits and selection changes preserve original input ownership throughout upload and acceptance.
Failures remain inline with message, hint and a copyable command. The files remain removable
and retryable. Pasted PNGs live in the app-owned Application Support/ComposerAttachments directory
so drafts survive relaunch; queued local references may still require them. Removal does not
remove source files. Queue rows show an attachment count and names in help, preserving the
CLI descriptors through edit/reorder. Native transcript user rows draw compact attachment chips
from the optional descriptors; the app never opens host paths locally or inserts a duplicate row.

Provider decoding, image decoding and the native file picker capture the original immutable draft
scope before waiting. Their files and validation failures return to that scope even after explicit
same-name replacement selection. Terminal drops capture the selected unit/launch/conversation
revision and surface before provider or upload waits; queued batches retain that capture. Selection,
surface, reconnect, launch or revision changes prevent automatic paste, including an away-and-back
surface change. First native-ID binding at the same revision leaves that ownership unchanged.
Completed paths remain copyable across subsequent uploads and failures, grouped by their original
conversation projection. A file drop never sends input.

The Send message sheet uses the same captured unit/launch/conversation revision and persisted
input receipts as Chat. Its unsent text has a separate local draft scope; submission atomically
consumes only that text and records the input, preserving an equal or independently edited Chat
draft. Next sheet edits survive completion, reopening and relaunch and remain available in Saved
Drafts. Unknown outcomes retain exact text and operation inspection, fence another send, and never
dismiss as success. A confirmed unaccepted refusal keeps the sheet text available for an explicit
retry with the same local input identity. Optional ownership fields stay optional for older services.

Mock mode never reads selected files, saves pasted images, opens file panels or invokes upload/send
processes. Preview fixtures create synthetic in-memory thumbnails and paths only. Render
`chat-attach-empty/file/many/failed/unsupported/queued/uploading/sent/range` through the standard
all-theme, small/large, normal/high matrix. Attach is cataloged as a control with intentional
Tab/Space discovery; Paste remains native. No global find/search routing changes.

## 25. Find in conversation history

⌘F opens a compact find bar in Chat, including from the composer; with the sidebar focused it retains
sidebar filtering. Terminal owns ⌘F. ⌘G / ⇧⌘G move through literal case-insensitive occurrences in the
loaded feed while find owns focus or history has focus; composer and other fields retain those keys.
Escape closes a focused find bar. The query never invokes the CLI for loaded events. Match text is
accented/underlined, the current occurrence has a double underline, and navigation scrolls its event
into view. Counts show zero or current/total. Find does not change the 400-event retention limit.

Search earlier history uses `search QUERY UNIT --host H --limit 30`; More results/Continue search
passes `--before`. ⇧⌘F and Edit › Search Conversations open the native search sheet across inventory
hosts, grouped by host/unit. Selecting a result reads `transcript --session SID --around EID` and opens
Chat in read-only context, with its match highlighted. No follower, composer, session creation or
terminal attachment runs for this historical view. Return to latest reconnects the live conversation;
closed units remain browsable through their search anchors. Historical context pages retain the session
selector. A native sidebar selection callback reflecting the already displayed History page keeps
the historical context and Find mounted; choosing another page closes that context.
Requests capture their generation and selection; stale completions cannot replace a new query.
Results retain at most 300 hits, and surface index continuation, coverage warnings, inline errors, hints,
copyable commands and Retry. No modal alerts. All process calls use CLI.swift.

§13 shortcut additions: Find Next ⌘G, Find Previous ⇧⌘G (Conversation scope), Close Find Escape
(Conversation find scope), Search Conversations ⇧⌘F (General); ⌘F is contextual Find. Terminal keeps
its find keys and composer editing yields only ⌘F deliberately. All titles/keys live in Shortcuts.swift;
menus and the searchable reference read that catalog. Preview screens `chat-find-zero/one/many/earlier/
loading/error/context` and `history-search-results/empty/loading/error/indexing` use synthetic fixtures only.
Render all ten themes at both sizes and normal/increased contrast. The control-state gallery includes
match styling. See design/system.md for the compact find geometry.


### Plain shell beside the agent

Unit menus and the searchable palette offer the secondary Open Shell action, below
Open Terminal in the Unit menu. It opens an independent native macOS terminal window
using the shared Ghostty surface and theme, leaving Chat and Terminal attachment available
in the main window. The app preflights `attach UNIT --shell --dry-run`, retains CLI
errors/hints/copyable commands, then runs only `airship attach HOST:UNIT --shell`.
Closing the window closes its shell; the agent keeps running. An ended shell offers
Open Again and a selectable recovery command. Mock mode starts no shell or window.
Managed attachment and shell requests capture the immutable unit selector. Terminal process
identity includes unit and launch, independently of native conversation ID and revision. Unit or
launch replacement synchronously cancels the old plan read and releases its surface before a
replacement view can mount. Late plans and old teardown callbacks cannot acquire a newer surface.
Reconnect retains the selected immutable unit. First native-ID binding and same-process clear
preserve the existing Terminal; raw pane and independent shell routing remain compatible.
Feed errors cancel pending plan reads with explicit reconnect recovery, while established native
surfaces remain attached across metadata failure and service loss. Their transport reports exit;
feed recovery alone neither retires the surface nor starts an attachment loop.

## 26. Programmatic sessions

The host source list recursively nests every unit under its same-host `parent`, including
agent-created lanes. Bare parent names and same-host qualified names are supported. Missing,
cross-host and cyclic references appear as roots. All branches begin collapsed; direct-child
counts and trailing disclosure triangles share the ordinary 32 pt/13 pt row and activity mark.
Each level indents 16 pt. Left/Right and visible-order keyboard navigation follow the tree.
Filtering presents matching units flat. The operator's minimal tree supersedes extra status chips.

Lanes, runner units and parented agents are treated as programmatic, including orphaned
children. Command lanes (`kind:command`, or lanes with no runtime) open command details,
not Terminal. Details read `show` for `spec.argv`, nullable observed `exit`/`finished`, and `peek
--lines 200` for the live output tail. While a command is running and its detail is visible,
these bounded reads refresh every two seconds, sequentially; switching, hiding or locking
ends the refresh task. Mock mode reads once and starts no process. The tail is retained pane
output, not a durable log; absent output says so. Unknown exit/time data never imply success.

Finished programmatic units show a bounded, scrolling result card (status, summary, recorded
commits/links, blocked/assumed notes and denied commands) above read-only Chat. `show.exec`
provides recorded final responses and additional denied commands when available. No app reads
runtime files or host paths. Running programmatic Chat is read only until an explicit Take over.
Authorization is in memory, scoped to host/unit/session/start identity, and cannot enable a
finished or command unit. Send, interrupt and queue mutations enforce that gate as well as the
visible composer. This changes neither CLI permissions nor the ready gate. Missing units are
read only except an app-created fresh session awaiting its first status frame.

Chat keeps its explicit unavailable reason with Retry/Open Terminal, including read-only
views. The terminal attachment is created only after an explicit Terminal action. Synthetic
fixtures are generated by `Fixtures/generate.py`; previews are
`programmatic-tree/command/finished/running/takeover/unavailable`, with no real runtime launch.

Queue draft placement retains its optional `draft` discriminator and captured send mode. A completed placement is shown as placed in Terminal with an explicit Return action by the user; it is never a submitted user event. Exact queue recovery can settle an unknown placement, and subsequent queue/completion callbacks cannot regress that settled state. Older rows without the optional field retain the locally captured placement mode.

Programmatic detail and command-log reads capture the same selected immutable unit, launch and conversation revision. Selection, launch/revision changes, hiding, disconnection and shutdown cancel the owned read synchronously before replacement state is installed. Late replies cannot populate another projection. Missing feed rows and an unchanged-revision first native ID retain the mounted owner. Command logs retain their single visible bounded polling task; transcripts gain no timers.

An incompatible transcript schema, undecodable known frame or oversized complete or partial record
ends the owned reader and reports one visible failure requiring resync. Later bytes cannot appear
continuous with history before the lost record. The app clears incomplete history, cancels pending
reads and retains the failure until explicit reload; a held optional tail read cannot defer or erase
the loss. Reload starts one fresh tail/follower pair without replaying input or changing drafts,
attachments, accepted records or uncertain operations. Unknown optional event types and fields
remain forward compatible. Live records are bounded to 1 MiB; initial page records to 64 MiB.
Known transcript fields decode without dropping malformed array members; missing optional fields
remain supported. Direct tail, paging, historical and full-event reads apply the same integrity rule
and show an explicit resync failure for a successful envelope with malformed data.
Protocol resync errors require explicit reload. An explicit open or authenticated replacement
binding permits one automatic identity-reset reload; repeated resets cannot renew that budget.
A first native-ID binding remains eligible for its normal single reset without changing input ownership.

Rolled-back move recovery uses the optional public move record `unit_id` and original source host. Retry and Another Host retain that immutable selector through preflight and dispatch. Legacy records without it remain Details-only; the client never resolves their historical owner through a current display name.
