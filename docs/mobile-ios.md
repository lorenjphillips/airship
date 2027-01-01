# Airship for iOS

`ios/AirshipMobile.xcodeproj` is a small native SwiftUI client for an existing Airship
controller. It supports connecting, grouped session search, host and session inspection, structured chat, conversation search, recent output, queued messages,
individual decision answers, runtime dialog review, host usage, BYOM availability, live thread settings,
archive browsing, resume and disconnect. It includes an interactive, service-free demo.
The [parity audit](#phone-parity-and-scope) and [ordered plan](#ordered-implementation-plan)
distinguish available features from planned work.

The app targets **iOS 27.1** and uses the SDK selected by **Xcode 27.1 or newer**. Apple's
[Duo announcement](https://developer.apple.com/news/?id=kkphp5qo) identifies Xcode 27.1 as
adding iPhone Duo development support. Its
[preparation guide](https://developer.apple.com/iphone-duo/prepare/) recommends rebuilding
with the latest SDK and removing screen-size and orientation assumptions. The
[Xcode requirements](https://developer.apple.com/xcode/system-requirements) list the SDK
and host OS requirements.

## Run and check

Open `ios/AirshipMobile.xcodeproj` in Xcode and choose the `AirshipMobile` scheme. Select
your own signing team for a device build. No team or signing identity is committed.
Choose **Try demo** on the connection screen, or add `--demo` to the scheme's launch
arguments. The demo uses the same requests and decoding as a connection, with an in-memory
transport. Collapse **Search experience**, search for **review-ui** and clear the search
to restore the collapsed tree. The separate **Lanes** section on Build box contains
a session whose orchestrator is on another host. Send a message to a Workshop session,
answer the flag question, and search **Needs you** for **storage** to see a read-only
machine proposal. Open **review-ui → Review dialog** to inspect a screenshot replacement,
expand **Screen context** and confirm a single choice. Use **Settings → Offline demo** to
inspect stale data and disabled writes. Demo launch and previews do not access Keychain,
start services, or run the CLI.

### Headless checks

From the repository root on a Mac with Swift 6 Command Line Tools, run

```sh
export AIRSHIP_TEST_NO_SERVICES=1
CARGO_BUILD_JOBS=4 make check </dev/null
make lint </dev/null
ios/Scripts/check.sh </dev/null
(cd ios && swift build --jobs 2 </dev/null)
```

The package has no downloaded dependencies or XCTest requirement. The script uses
disposable homes, a network-denying sandbox, closed stdin, timeouts and two compiler
jobs. It runs `AirshipMobileChecks` with in-memory transports and fake credential
stores, then parses the SwiftUI sources. It checks app source and resource membership,
local Core linkage, both build configurations, the shared scheme, the icon and accent
assets, transport settings and the privacy manifest. The manifest declares no tracking
or data collection and lists app-only UserDefaults access for appearance.

The integrated checks run one store through each of the following bridge modes.

| Bridge status | Expected workflow |
|---|---|
| All recognized groups advertised | Review and start New Thread, read 600 transcript events in 40-event pages, follow a guarded send, edit its queue entry, interrupt the turn, load usage and provider reports, browse history and resume. |
| Legacy status without `mobile_capabilities` | Use status, decisions, peek, send and answer only. Show the last 100 output lines, read-only queue and recent history from status. Disable launch, interrupt, resume and report requests. |

Both runs search nested sessions with a partial host, route a foreground alert,
answer an ask and check eviction of old output and alerts. Each pauses during a
write, attempts reads and writes while paused, reconnects and receives a late
receipt. The draft stays unconfirmed and the request log must show no background
traffic or replay. A replacement connection must reject the previous status reply
and clear cached content before disconnect. The checks inspect bearer isolation
and check that diagnostics omit synthetic tokens.

### Outstanding release evidence

**Pending for the integrated tree.** An earlier unsigned simulator build predates
the completed phone workflow. SwiftPM builds Core and the checks. SwiftUI type
checking, asset compilation and signing still need separate evidence. On the
designated Xcode 27.1 or newer host, record the commit, Xcode and SDK versions,
destinations and results of both unsigned builds.

```sh
derived=$(mktemp -d)
for destination in 'generic/platform=iOS Simulator' 'generic/platform=iOS'; do
  xcodebuild -project ios/AirshipMobile.xcodeproj -scheme AirshipMobile \
    -configuration Release -destination "$destination" -derivedDataPath "$derived" \
    -jobs 2 CODE_SIGNING_ALLOWED=NO build </dev/null || exit 1
done
```

Keep GUI checks off contributor hosts. Record the following separately before release.

- **Demo on the Xcode host** — Check ordinary iPhone and compact and expanded Duo
  layouts, folding and rotation with a draft open, both appearances, accessibility
  Dynamic Type, VoiceOver order and focus, software and hardware keyboards and
  Reduce Motion. Include long questions, offline recovery and disconnect during a write.
- **Signed device integration** — Use a dedicated test controller and test account.
  Record device and OS, bridge revision and enabled groups, connection and Keychain
  restore, guarded delivery, partial-host behavior, foreground recovery and disconnect.
  Keep credentials, addresses, conversation content and private paths out of evidence.

## Connection

The operator runs the optional foreground `airship mobile serve` on the controller.
Its HTTP listener must remain on loopback, behind an operator-configured trusted HTTPS
reverse proxy or Tailscale Serve. Keep that foreground command running while using the
app. Consult its CLI help for port and token configuration. This project does not install
that service or configure a proxy.

For Tailscale, follow the official
[iOS installation guide](https://tailscale.com/docs/install/ios): install the separate
Tailscale app, approve its VPN configuration and sign in to the same tailnet. Configure
[Tailscale Serve](https://tailscale.com/docs/features/tailscale-serve) on the controller
to proxy the loopback port using HTTPS. Serve is private to the tailnet, requires tailnet
HTTPS certificates, and respects its access rules. Use the resulting HTTPS origin in
Airship, plus the mobile bridge's bearer token. Tailnet membership does not replace
bearer authentication. Public Funnel exposure is outside this slice.

The connection screen accepts an HTTPS origin, including an optional port. It rejects
HTTP, embedded credentials, paths, queries and fragments. Certificates must pass the
system's normal trust checks. There is no insecure-certificate switch. Redirects,
including same-origin redirects, are refused. Enter the final HTTPS origin directly.

After the first successful status read, both origin and token are stored in one
non-synchronizing Keychain item with
[`kSecAttrAccessibleWhenUnlockedThisDeviceOnly`](https://developer.apple.com/documentation/security/ksecattraccessiblewhenunlockedthisdeviceonly).
There is no defaults, file, cookie, credential-cache or logging fallback. A save failure
closes the attempted connection. **Settings → Disconnect** cancels requests, clears
in-memory host/output/action state, and deletes that Keychain item. If deletion fails,
the connection is still closed and **Forget saved connection** remains available with
an explanation. The demo leaves any previously saved connection alone.

### Phone settings and recovery

Open the gear in Sessions or Needs you for **Settings**. Appearance follows the system
until you choose Light or Dark. Only this choice goes into app defaults. Foreground
alerts start off for each connection. **Try demo** from Settings asks before clearing
drafts and closing the current connection. Demo starts with the current appearance.
Changes made in demo reset when you leave. Use
**Reconnect saved connection** to return to a previously saved controller.

**Bridge access** lists optional features advertised by the controller. An older bridge
and one with all optional features disabled can look identical. An enabled feature can
still be unavailable on a particular host or session. When offline, check your private
network and the bridge, then use **Refresh connection**. If a token has expired,
disconnect and enter the current details. If no hosts appear, check the controller’s
inventory and refresh.

Expand **Redacted diagnostics** in Settings or after a failed connection to review the
text before copying it. The report uses the app version, protocol, connection state,
counts, error categories and recognized capability names. It omits addresses, tokens,
host names, paths, messages and server-provided explanations.

In Xcode, check the gear, connection help, theme changes, Reduce Motion, VoiceOver at
large text sizes and the app switcher cover with Settings open.

## Wire contract and delivery

### Bridge compatibility

All results reuse the `airship/v1` envelope and optional-tolerant data fields from
[`protocol.md`](protocol.md) and `app/Sources/Airship/Model.swift`. The app requires a
valid envelope schema, success flag and matching command. It keeps useful partial read
data, labels unreachable hosts and disables their writes. A failed poll retains the
last snapshot with a visible offline state; failed inbox reads retain decisions and
disable answers until the inbox is current again. Partial inbox reads use the bridge's
`error.details.hosts` to retain failed hosts' last known decisions and pause their answers;
successful hosts remain usable. If those host identities are unavailable, answers pause
for the whole inbox until a complete read succeeds.

The top-level `mobile_capabilities` array on a status envelope advertises optional
bridge groups. Core recognizes `conversation-send`, `dialog-read`, `dialog-reply`,
`launch-read`, `folders-read`, `framework-read`, `lane`, `start`, `live-settings`, `history-read`, `history-resume`,
`queue-write`, `unit-commands`, `interrupt`, `refresh`, `auto`, `transcript`, `search`, `usage`, `inspect`,
`session-title`, `session-restart`, `session-stop`, `session-close` and `providers`.
The [bridge](mobile.md) requires explicit `--enable GROUP` flags. An empty array and
a missing array both select basic access. The phone polls status while active. The
sixth default bridge route, `/v1/status/stream`, is unused by the phone.
Missing, malformed or unfamiliar groups grant no extra access. Each valid status snapshot replaces the
previous set, including on partial reads. Advertised features go stale while offline or
paused, or when a requested host is unavailable. Availability is loading during connection
and reconnection. Changing connections clears the advertised set.

| Request | Existing command behind the bridge |
|---|---|
| `GET /v1/status` | `status --host all` |
| `GET /v1/decisions` | `decisions ls --host all` |
| `GET /v1/launch-options` | `launch-options --host all` |
| `POST /v1/lane` | `lane inspect 42 --host box-a --tier review` |
| `GET /v1/projects` | `projects --host all` |
| `GET /v1/folders?host=box-a&path=~&prefix=&limit=40` | `folders --host box-a --path ~ --prefix "" --limit 40` |
| `GET /v1/accounts?host=box-a` | `accounts ls --host box-a` |
| `GET /v1/transcript?target=host%3Aunit&tail=40` | `transcript host:unit --tail 40` |
| `POST /v1/search` with `{"query":"basil"}` and optional `before` | `search --host all --limit 30 -- basil` |
| `GET /v1/peek?target=host%3Aunit` | `peek host:unit --lines 100` |
| `POST /v1/send` with `{"target":"host:unit","text":"…"}` | `send host:unit --text … --queue` |
| `POST /v1/conversation/send` with [conversation guards](mobile.md#request-contract) | `send host:unit_id --queue --launch-id … --conversation-revision … --text …` |
| `POST /v1/answer` with `{"host":"host-id","id":"decision-id","text":"…"}` | `answer decision-id --host host-id --operator --text …` |

When status advertises `conversation-send`, missing or invalid identifiers disable
sending. The app never retries a guarded request through the original endpoint.
Without that capability it uses `/v1/send`, which cannot detect a change between
the last status read and delivery. Older snapshots lacking a launch or revision use
available start and session metadata to distinguish conversations locally.

Sessions that accept messages open ready to type, including children of another
session. Runner lanes, commands and finished sessions are locked. A lane whose
`process_kind` is `session` reads its queue and stays open until it finishes.
`caps.oneshot` is true for every lane, so it only decides when a controller omits
`process_kind`. A locked lane or command offers **Open orchestrator** when its owner chain
reaches one, on any host. A stopped session offers **Restart** when the controller
allows it. Otherwise the message says it cannot be restarted from the phone right
now. **Inspect session** is always available. If conversation details are
missing, the action is **Refresh**. During a move you can keep typing while sending
waits. If the session arrives on another host, open it there and use **Recover
drafts** to restore the text. If the move rolls back, the draft is still in place.

### Host, session and lane inspection

In Sessions, tap a host heading to inspect capacity, health, policy drift and recent
events. Session links use the shared directory. Open **Inspect session** to copy
IDs or the working folder, check framework chips and review move progress.
In demo, inspect **Build box → build-docs** for a completed command, recorded
link and move history on an unreachable machine. A reachable host with a status
error also shows last known data. Missing values display as unavailable.
Diagnostic copy includes host and managed target IDs, health and error codes.
It omits server addresses, free-form errors, folders and result text.

Status provides the initial details. Enable [inspect](mobile.md#inspection) to
refresh one host or load one managed lane result when its sheet opens.
Core uses one shared read slot and checks host, unit, launch and connection
identity. Host retries affect only the sheet until the next status poll, so a
retry cannot enable writes. The phone skips transcript and output requests
for command lanes. Recover moves and inspect logs on Mac.

In Xcode, verify stale headers, long paths, session navigation and read-only
result links with large text and VoiceOver.

### Usage and BYOM

The Usage tab uses the [optional host reads](mobile.md#request-contract) when a host is
selected or becomes reachable, including after the app resumes. **Refresh this host**
requests the readings again. Enable `usage`, `providers` or both. These groups have their
own narrow projections so they work independently of launch permissions. The demo shows
a limit window, a signed-out account, a configured model and a missing key on Workshop.
Check large text, VoiceOver percentages and host switching during refresh in Xcode.

Each refresh uses one on-demand slot and reads enabled sections in sequence.
Core verifies the envelope host, keeps up to four hosts in memory and labels partial or
failed sections. A failed section keeps its previous data. Status polling never requests
reports. Disconnect and changes to report permissions clear the cache.

Account snapshots supply plan limits. Never sum percentages or infer a plan from retained
tokens. The clock marks observations older than 15 minutes or over one minute ahead stale.
Missing readings and elapsed resets have no current percentage. Token totals can include
work before a move or resume. BYOM lists visible model IDs from installed runtimes by
account and provider ID. A key on the host does not prove that the endpoint will accept it.
Repair sign-in and keys on the owning computer.

### Live thread settings

Enable both `launch-read` and [`live-settings`](mobile.md#request-contract). In the demo,
open **review-ui** and select **Session settings**. Core loads the roster
and account limits on demand. Provider and model form one choice. The phone edits the
refresh limit only for refresh-capable sessions. Windows, defaults and keys stay on Mac.
Pending settings are read-only until settled. Reviews expire after five minutes and
close on a changed launch, selection or connection.

Account recovery is a separate restart that carries the conversation to the selected
account. **Wait for reset** and **Cancel** dismiss without a write. Immediate changes
require explicit interruption consent. A restart keeps the old composer draft available
through draft recovery. In Xcode, check restart warnings, exhausted account recovery,
large text and stale or read-only sessions.

### Conversation titles and session actions

Long-press a session or open its **Session view** menu. Enable each action separately
with [the companion groups](mobile.md#request-contract). A manual title can be reset to
automatic naming. Reviews expire after five minutes. Changes to the launch, revision,
or session invalidate the review. Stop, restart and close also require the same unit
phase. Stop and close reviews show how many running lanes will stop too, and expire
if another lane starts. Changes in turn activity leave the review open. Lanes stay protected even while idle.

In demo, use **review-ui**. Confirm **Stop**, then review **Undo stop by restarting**
after status confirms the same stopped session. Cancel or confirm the restart.
**Close to history** removes the unit and preserves its history. Old drafts remain
available for explicit recovery. If the receipt is uncertain, verify on Mac before
acknowledging it. The phone never retries or undoes a session change automatically.

In Xcode, check both menus, cancellation, selection after close and retained drafts.

### Context and nudges

In demo, answer the **review-ui** dialog. Expand **Context
and nudges**, review turning nudges off, then request a refresh. The demo keeps the
handoff pending. In Xcode, inspect the current token count, limit, cooldown, disabled
reasons, confirmation and cancellation on a narrow display and with VoiceOver.

The [refresh and auto permissions](mobile.md#request-contract) work independently.
The phone requires an idle session for both controls. The service checks idleness
for manual refresh. A cooldown blocks refresh while leaving nudge settings available.
In Xcode, test with the phone clock ahead of and behind the Mac. The phone compares
the deadline with its own clock, and the Mac enforces the actual cooldown.

A queued or sent request does not establish completion. Check the status phase and
queue. If delivery is uncertain, inspect the Mac before acknowledging the result.
The phone never retries the change automatically.

### Requests and delivery

Every request carries `Authorization: Bearer …`. Requests use an ephemeral session with
no cookies, cache or stored URL credentials. Responses are bounded to 4 MiB, requests
allow 55 seconds of inactivity and 65 seconds total so the bridge can report its bounded CLI result, and message input is limited to the bridge's 16 KiB of UTF-8 text
and 32 KiB encoded JSON body (including escaping and field names). Null characters are
rejected before submission. Unit targets are qualified with their inventory host; tmux
pane targets are never sent as unit names. Writes require a recognized delivery receipt;
an empty or mismatched receipt leaves delivery unconfirmed.

### Composer and interrupt

In demo, open **build-search**, type `/re` and select the review skill. The composer
inserts its native invocation and preserves trailing arguments. At the end of a slash
token, up to eight case-insensitive prefix matches show hints and mark Mac-only commands.
Core caches up to 512 [unit-commands](mobile.md#request-contract) entries for 30 seconds
per selection, conversation, runtime and folder. Use **Refresh commands** after expiry.

**Paste** inserts plain text. **Insert path** adds text such as `workshop:/demo/Garden`
without reading a file. Both require the original selection and draft. Press **Send** explicitly.

Enable [interrupt](mobile.md#request-contract) separately. Tool activity keeps confirmation
open. A session, launch, revision or turn change closes it. Without `turn_id` a new turn can
start between polls. Check the computer before acknowledging an uncertain result.
In Xcode, verify hardware keyboard selection, VoiceOver, multiline paste and interrupt
confirmation and cancellation on a narrow display.

### Server queue

Expand **Server queue** in session detail to inspect the last status snapshot.
In demo, open **build-search**, then use **Actions** on the
first pending message to edit it or move it later. Check VoiceOver order, cancelling
an edit and a delivery change while editing on an Xcode host.

Legacy controllers show read-only entries. Changes require [`queue-write`](mobile.md#request-contract),
a live writable conversation, a matching queue, distinct message IDs and a server revision.
Only pending text in the current conversation with an empty attachment list can be edited.
Editing uses a separate field. A changed snapshot disables Save and leaves the replacement
available to copy. Earlier and Later swap current pending messages, preserving the positions
of messages kept from previous conversations. Reordering pauses during delivery.

Confirm cancellation to remove a pending message, including a kept one. Dismissing
uncertain delivery stops receipt checks and cannot undo delivery. Delivering
rows are read-only, and a delivered message leaves the list. Each change submits once, then refreshes status even on
conflict. An uncertain response requires explicit review before another queue change.

### New Thread

In Sessions, open **New Thread** from the toolbar to continue a draft or under a
host to select that machine. Tap the destination to search cached projects and
recent folders, enter a remote path or choose Home. **Browse on host** uses
[folders-read](mobile.md#folder-browsing) to fetch up to 40 children. Search filters
the current page locally. Submit a prefix to request a narrower list. Changing
hosts cancels the previous read. Only the remote machine resolves paths.

In demo, choose Workshop, then Home and search for **gar**. Compare `Garden` and
`garden` and the two projects named Garden by their full paths. Enter a prompt,
enable a worktree and switch to **Search experience**. Reopen the draft in
**Offline demo** to check the text, folder and cached navigation. Disconnect clears
the draft. Check compact navigation, VoiceOver path labels, keyboard dismissal
and restoration on an Xcode host.

With `launch-read`, Core warms an in-memory catalog when the foreground connection
gains eligible machines. Catalog reads share two slots with Recent output, transcripts,
commands, dialog reviews and usage reports. User requests take priority. Scheduled polls leave ongoing catalog
reads alone. A failed, truncated or offline section keeps its last rows for browsing
and blocks launch readiness on that machine. Opening New Thread calls
`warmLaunchCatalog()` to retry incomplete reads even if the eligible machines haven't
changed. Accounts use the responding host and full account ID. The draft checks
exhaustion against the supplied time and respects both launch and status capacity.

Recent folders use the machine and case-sensitive path. Live sessions take precedence
over archives with the same machine and session ID. An inherited folder or an explicit
edit survives late reads. Only the fields the user chooses become explicit. For
example, typing a prompt leaves the suggested machine and folder free to update.
Switching machines resets the folder, account and worktree choice while keeping
the prompt.

### Review and start

Enable `launch-read` and [start](mobile.md#start-a-thread). In demo, select
Workshop and **agent**, enter a message and tap **Review start**. Review the
host, permissions, folder, worktree and runtime choices. Cancel to keep editing
or tap **Start thread** to open chat with that first message. Clear the message
for **Review idle start**. Whitespace alone is rejected. Starts support the
built-in agent and orchestrator roles. Other framework roles remain viewable
in the picker. Use the Mac to launch them.

Core freezes the request for five minutes and rechecks selection, access and
capacity on confirmation. A single submission refreshes status. Navigation
requires agreement on the host, derived name, role, permissions, unit ID and
launch ID. After uncertainty inspect Sessions and the Mac before acknowledging.
A fresh review of the same request reuses the previous uncertain request ID
while connected. Changed input gets a new ID. Disconnect clears the draft and
request ID. No automatic retry runs on reconnect.

In Xcode, check review, cancellation, progress, failure recovery and navigation
on compact and expanded layouts.

### History and resume

History starts with the selected host’s status rows. Search filters the loaded
titles, names, folders, destinations and archive IDs. With
[`history-read`](mobile.md#archived-sessions), load up to 100 records on demand.
Core keeps one expanded list and drops it when recent history changes, access
ends or the connection pauses. New Thread recents and search can use
`destination(for:)` with the same `RecentSession.ID`.

A unique open session on the owning host or reported move destination opens
directly. Moved records never launch on the source. With `history-resume`,
review the archive and choose an available unit name. Confirmation expires
after five minutes. Core checks the record again, submits once and opens chat
only when the receipt and status agree on host, unit ID and session. After a
lost receipt, check Sessions and the Mac before authorizing another attempt.
Permanent deletion stays on Mac.

In the demo, select **History → Garden layout** on Workshop. Change the occupied
name **planner** to **garden** and confirm. Returning to the row now opens that
session. In Xcode, verify the empty list on Build box, large text, conflict
recovery, dismissal during refresh and navigation back from chat.

### New Thread launch options

Enable `launch-read` for installed runtimes and accounts. Add
[framework-read](mobile.md#framework-catalog) for role and tier lists and `providers`
to exclude providers with a reported missing key. The host still checks availability.
Without framework metadata, use the built-in interactive roles accepted by the host.

In the demo, choose Workshop and **planner**. Check the inherited review tier and
its fallback order. When an inherited or explicit tier lists ordered options,
at least one must match the role runtime and your filters and have a usable
account or provider.
Selecting the tier alone leaves runtime and model selection to the host.
Choose **stub** to select an account, search for **sample-large**,
and compare Native and lab. An explicit native model clears any default provider.
Custom IDs use a single line of up to 1,024 UTF-8 bytes without leading or
trailing whitespace. Changing models clears incompatible effort. Context sizes
are roster estimates.

A missing roster timestamp, one over ten minutes old or more than a minute ahead
blocks model and effort overrides. Refresh models on the host, then tap **Refresh
options**. The phone never probes runtimes. In Xcode, verify long labels, search,
defaults, VoiceOver and the exact **Review selection** text.

### Framework lanes

Enable `launch-read`, `framework-read` and [`lane`](mobile.md#framework-lanes).
In the demo choose **Workshop → New Lane**, select **inspect** and enter PR number
**42**. Optionally add task text and choose an ordered tier model. Review the host,
permissions, role, reference and possible effects before tapping **Launch lane**.
A lane uses the host's configured framework and workspace. The phone has no shell,
script, flag or permission controls.

Core checks the host, capacity, framework snapshot (up to five minutes old) and
choices again on confirmation. A matching receipt and fresh status open the lane
in Sessions and expand **Lanes**. If the result is uncertain, check the host before
acknowledging. Refresh and reconnect never submit a draft. In Xcode, check invalid
references, cancellation, confirmation and navigation from a collapsed group.

### Foreground alerts and quick navigation

Open **Go to** from any tab to search hosts, sessions, Needs you, recent history
or New Thread. Enable **In-app alerts while active** there for this connection.
The count shows the same 32 most recent unhandled alerts as the list. Tap a row
to open its destination or **Clear alerts** to dismiss all. The Needs you badge
still counts the inbox. A changed launch or missing destination cannot redirect
a tap to a replacement session. Drafts stay with their original conversation.

Alerts reuse foreground status and inbox reads. Initial snapshots, returns from
background, controller reconnections and gaps over 60 seconds establish a quiet
baseline. A host alert requires 30 seconds of successful status reads showing a
previously reporting host as unavailable. Free memory below 15%
alerts once until recovery. Host events, new decisions and completed or failed
lanes use generic labels without message bodies. Turning alerts off or disconnecting
clears the in-memory ledger. No system notification permission is needed.

In Xcode, check VoiceOver labels, continued typing when an alert arrives and
compact navigation between Sessions and Needs you in both directions.

### Needs you

Search filters operator asks, proposals and runtime blockers without changing the badge.
Decisions use the inventory host and decision ID together. A repeated pair is ambiguous
and disables answers. Asker links use the session directory on the decision host, or the
reported caller host for an external request via a session. A missing, ambiguous or
inactive asker has no link. A decision's age counts from the reported seconds when the
phone received it, or from the creation time. A blocker's age is corrected by the clock
difference in the last status. Both keep advancing while polling is paused.

Only open asks with an absent or null `action` accept text. Every other action value,
including malformed and unfamiliar records, requires Mac review. Machine proposals show
the destination, SSH alias and check results. Settings proposals show the command and any
warning about launched programs. The warning can name only one host of a larger change, so
review every affected host on the controller. Moving decisions stay
read-only until arrival. If delivery was uncertain before the move, inspect Terminal
on the Mac before resolving it. The phone never queues an answer for a move.

A session with a `blocked` record appears even if its activity is still working or idle.
The session detail explains how to wait for an account reset, switch accounts, sign in,
review folder trust or permission bypass, or select a conversation on the computer.

From either Needs you or Sessions, **Review dialog** uses the [managed dialog
routes](mobile.md#managed-dialogs). With `dialog-read`, Core fetches the current permission
or question menu and up to 4,000 characters of screen context on demand. With
`dialog-reply` too, select one permitted option and confirm it separately. The phone
keeps the original numbering, including gaps for computer-only choices.

The reply carries the inventory host, stable unit ID, prompt kind, fingerprint and
one-based choice. A changed prompt clears the selection and requires fresh review.
Closing the sheet, changing sessions or reconnecting discards the selection. If delivery
is unconfirmed, inspect Terminal on the Mac before tapping **I’ve checked**. The phone
never replays a choice. Older controllers and unsupported dialogs require computer review.

Recommendation and option controls copy the exact source text into the answer field.
**Send answer** submits that text without client-side trimming or paraphrasing. The existing
CLI's `answer --text` strips trailing whitespace when storing the answer, including when
the submitted text came from a recommendation or option. Leading whitespace is preserved.
There is no accept-all, client outbox or automatic write retry. **Queued** means the server
accepted delivery for a later ready point. If a write times out, is cancelled after submission, or has an
unreadable/uncertain response, the draft stays and another send is blocked until the
operator checks output or decision status and explicitly chooses **I've checked**. A
new write still requires pressing Send. Drafts stay in connection-scoped memory, keyed by
host and conversation or decision, across selection changes and foreground transitions.
A rename preserves the draft. A replacement, relaunch or new revision starts with
a separate composer and receipt. **Recover drafts** lists displaced drafts in Sessions
and session detail. Review uncertain delivery first, then discard the draft or restore
it into an empty composer on the same host, or into the same unit ID on the host it
moved to. Recovery never sends a message. A confirmed
write clears a draft only if its UTF-8 bytes still match the submitted text. Failures and
unconfirmed writes preserve it. Disconnect or connection replacement discards drafts and
feedback. Drafts are never saved to disk.

### Refresh and connection lifetime

Status and decisions are polled about every five seconds while active. Refresh schedules
the visible session’s chat or recent output independently so a slow read cannot stall polling.
Core allows two on-demand reads at once, leaving room for status and decisions on the
four-connection session. A host has one slot per read kind. Identical requests share work,
and a new target in that slot cancels the old read. The last eight output results or
errors stay in memory. A failed read retains the previous output and marks it stale.

Backgrounding cancels polling and in-flight networking, marks pending writes unconfirmed,
and covers the UI for the app switcher. Foregrounding creates a new session and refreshes
reads. Connection generations prevent late completions from crossing disconnect/reconnect
boundaries. A read begun before an acknowledged answer cannot restore that decision
to the inbox.

### Session chat

Sessions and Needs you open **Chat** when the bridge advertises
[transcript pages](mobile.md#transcript-pages). Choose **Recent output** in the
session menu for the last 100 screen lines. Older bridges open that view directly.
Only the selected detail requests updates, including after a send.

In demo, open **Search experience**, expand **Edit garden filter**,
then choose **Show full message**. Copy the code or use **Copy last reply** in
the session menu to copy the original Markdown. The latter requires a complete
assistant message and no pending updates. If a full read fails, the preview stays
visible with **Retry full message**. An unavailable reply, a dropped
host or backgrounding mid-read counts as a failure. Replacing a read with another
one does not.

Type a draft, scroll up and tap **Earlier messages**. The first visible message
anchors the page. Send a message while browsing to see a pending update. Scroll
back to the bottom to resume following, or jump to the latest page. On an Xcode
host check anchoring, selection, keyboard focus, long lines of code and large
text at both compact and expanded widths.

Core requests 40 events and polls for changes
using the live cursor on foreground refreshes. Earlier pages and full messages use
the selected session. Indexed history cursors never replace the live cursor.

The active window keeps up to 400 events with a 4 MiB event budget. Browsing keeps
the reading anchor fixed, updates visible events in place and counts up to 400
distinct new event IDs. Resuming live re-reads from the cursor where browsing began
to keep loaded history. A reset or a gap in live updates requires a fresh tail.
Jump to latest explicitly fetches a fresh tail. If eviction or an expired earlier
cursor leaves a gap, Core requests a 40-event window centered on the first
retained event, typically adding about 20 older events. If the index cannot find
that event, Core keeps the current window and reports the error. A connection
failure keeps **Earlier messages** available for another try.

The reading anchor is saved when scrolling stops or the view closes, not for each
row that passes. Opening another detail saves it first, and stopping at the bottom
saves it when the host is unavailable. The detail keeps up to 128 prepared turns, prepares a turn again
only when its event or text limit changes and drops them all when it closes. An edit
that only changes Unicode normalization keeps the prepared turn.

Up to four inactive timelines share an 8 MiB memory budget.
Changing the conversation revision discards the previous window. Disconnect clears
all windows.

### Progress notes and tool runs

Chat follows the Mac rules in
[Progress notes and tool runs](chat-transcript.md#progress-notes-and-tool-runs-in-mac-chat-issue-555):
the same 600-character and 4-line limits, run grouping, categories and summary copy.
`ChatRuns.swift` in Core builds the rows. Retention, paging and find still operate on events.

- Notes read inline in the secondary color with no heading. A folded note joins the start
  of its Markdown blocks into one text, so 4 lines means 4 lines on screen at any text size.
- A folded note that is also truncated offers **Show full message** beside **Show more**.
  Loading the full text leaves the note open.
- A call is failed when its row says **Failed**, which on the phone includes a nonzero exit
  code. Interrupted calls now say **Interrupted**.
- A find match opens its run, tool details or note until the selection leaves it. It never
  saves them as open, and toggling one meanwhile saves it as closed. **Show less** is
  hidden on a matched note. Closing find returns to the run's summary if the row folded.
- A reading anchor can name a summary. It resolves as on the Mac when earlier calls join
  the run, and it protects the call it was named for from eviction.
- **Show less** returns to the top of a note that was the first visible row.
- The working line adds "· N tool calls" from two calls up. It is hidden while newer
  messages are pending or the live tail is not loaded.
- Rows keep the phone's uniform spacing. Read-only search context shows every event open
  and does not group calls.

These simulator checks are still owed: `simctl` hung on the build host for issues 558 and 602,
where Xcode reports that CoreSimulator is older than its build needs.
On an Xcode host check opening and folding runs, the 4-line clamp at large text sizes,
find across a folded run, and **Show less** from the end of a long note.

### Finding messages

Choose **Find messages** in the session menu. Previous and Next wrap through
up to 1,000 literal, case-insensitive occurrences in loaded chat text, tool
titles, output and diffs, or Recent output on older controllers. Find stays
on the phone.

Enable [search](mobile.md#conversation-search) for **Search conversations**
in Sessions or chat. Submit explicitly. Editing the query cancels the read.
Core keeps up to 300 distinct hits by host, unit, runtime, session and event,
and 20 coverage notices. Continue indexing or load another page on demand.
After a cursor expires, existing hits stay visible until a new search.

In demo, open **Search experience** and search conversations for **basil**.
With transcript access, each result opens a separate read-only window of up
to 40 events around the hit, plus the match. Title-only results open the
session tail. **Latest in this session** keeps the session selector even for
archives. **Return to latest** refreshes the selected live chat only when
it matches the hit. No search action resumes a runtime. In Xcode check focus,
match navigation, context return, empty results and error recovery.

### Chat text in Core

Prepare a `ChatTurn` from a visible transcript event. Human input, notices and
unrecognized events stay literal. Agent replies and progress notes use Markdown blocks
identified by event ID and starting line, so closing a streaming fence keeps its
identity. Inline styles and links can span soft line breaks within a paragraph.
Use hash-prefixed headings. Underlined headings and horizontal rules have no
dedicated styling.

Copy from `ChatTurn.copyText` or `ChatCode.copyText`. Fenced and indented code
keep the original indentation and line endings, including inside list items.
Fence lines are excluded from the code text.
Tool requests can already include a diff. Tool output stays literal, and structured
input is displayed as indented JSON with sorted keys. Tool input, output and diffs
show at most the first 200 lines or 16 KiB, whichever comes first. **Show all**
lifts the limit for that event, as does **Show full message** or a find match past
the limit. Copy always takes all the loaded text.

Inline formatting retains only text styles and absolute HTTPS links without
credentials. Images contribute their alt text. Preparation loads no resources.
Messages over 128 KiB or 4,096 lines stay literal, as does the remainder after
256 blocks. Oversized diffs retain their original text without line coloring.

## Native layout and brand

Sessions and Needs you are native tabs. Each uses
[`NavigationSplitView`](https://developer.apple.com/documentation/swiftui/navigationsplitview),
which collapses to a stack in compact widths and presents list/detail columns when space
allows. There is no device-name detection, pose API, fixed screen geometry or orientation
lock. Selection and in-memory drafts use host-qualified identities.

The Formation and wordmark source is linked from `app/Icon/Mark.swift`; colours match
the shared palettes in `app/Sources/Airship/DesignSystem/Themes.swift`. The icon is Ink with a full-bleed background and the system's
own mask, following Apple's
[asset-catalog guidance](https://developer.apple.com/documentation/xcode/configuring-your-app-icon).
`ios/Scripts/render-icon.swift` renders it from the same mark geometry. Standard iOS
buttons, text fields, tabs and navigation preserve native accessibility and interaction.
Desktop control sizes, shortcut requirements and restrictions on native controls do not
apply. Text uses Dynamic Type styles, state has a text label, output is selectable and
wraps, and controls have accessible names. There are no custom animations; the busy
indicator becomes text when
[Reduce Motion](https://developer.apple.com/documentation/swiftui/environmentvalues/accessibilityreducemotion)
is enabled. Apple's
[accessibility validation guidance](https://developer.apple.com/documentation/accessibility/testing-system-accessibility-features-in-your-app)
informs the pending device checks above.

## Phone parity and scope

This audit compares the Mac sources at `6f67a4dd` in [Airship](../app/Sources/Airship)
with [the phone views](../ios/App) and [Core](../ios/Sources/AirshipMobileCore).
This table preserves planning notes from across the slices. Numbers refer to the
ordered implementation plan below. See [bridge compatibility](#bridge-compatibility)
and the feature sections above for current behavior.

| Mac capability and source | iOS during planning | Phone decision |
|---|---|---|
| Setup, dependency checks, runtime sign-in, demo, guided tour and self-test (`Onboarding`, `SetupScreen`, `GuidedTour`, `SelfTest`) | HTTPS setup, connection help, Keychain restore/forget, interactive offline demo | Guide connection and recovery in 28. Install dependencies, authenticate runtimes and diagnose the host on the computer that owns them. |
| Per-host feed, cached startup, reconnect, partial errors, last seen, notices, command copy (`Feed`, `HostFrames`, `SnapshotCache`, `ConnectionStatus`) | Active polling, pull to refresh, memory cache, error hints and stale rows | Keep last good per-host reads in memory to limit sensitive data at rest. Add capability-aware reads in 02–03 and redacted diagnostics in 25 and 28. |
| Collapsible hosts, capacity, permissions, attention and activity, titles, role marks, filter, orchestrators, nested sessions and independent lanes (`Sidebar`, `SidebarHost`, `ProgrammaticSessions`) | 01 adds searchable host sections, selectable roots, nested disclosure, Lanes, role labels and stable targets. Host headers stay visible. | Preserve [tree semantics](sidebar.md) with expanded defaults on phone. Expose account, context, framework, pending, drift and move details on demand in 21–22 and 25. |
| Palette, recents, keyboard routing, numbered navigation, contextual menus, shortcuts and undo (`CommandPalette`, `ShellActions`, `KeyRouter`) | Two split-view tabs, search and native navigation | Use search, menus, explicit undo and a destination switcher in 24 and 27. Window focus, global chords and quit behavior belong to macOS. |
| Chat-first sessions, remembered Terminal toggle, transcript follow, pagination, recovery, working state, scroll position, jump to latest (`ChatSession`, `ChatTimeline`, `ChatPaging`, `Transcript`) | Structured chat, earlier pages, follow and pending counts | Use Recent output for unsupported controllers and recovery. |
| Selectable turns, Markdown, tables, lists, quotes, links, fenced code, copy, diffs, tools, thinking, notices and truncated messages (`Markdown`, `MessageText`, `ChatView`) | Selectable chat blocks, copy and expandable details | Prepare blocks in Core and render visible turns on demand. Never infer turns from a terminal capture. |
| Find, history search, context around a hit, retained sessions and return to live (`ConversationSearch`, `ChatHistory`) | Local find and bounded history search with read-only context | Verify focus, stepping and return to latest in Xcode. |
| Multiline drafts, saved drafts, send sheet, send or queue, delivery inspection, slash commands, skills, interrupt and locked states (`ChatView`, `ConversationDrafts`, `UnitMessageDraft`, `ComposerCommands`) | In-memory drafts, queued text, single submission, uncertain feedback. No revision guard. | Bind to conversation and preserve unsent work in 04. Lock only runner lanes, commands and finished sessions. Add scoped commands and interrupt in 14. Keep sensitive drafts off disk. |
| Queue progress, kept messages, edit, cancel, reorder and dismiss (`ChatQueue`, `QueueChange`) | Receipt only. The status snapshot carries queue data. | Show server state and use revision-checked actions in 13. Never use a client retry queue. |
| File drops, staged attachments, ranges, chips and draft ownership (`FileDrops`, `ChatAttachments`) | Text only | Accept pasted text and explicit path insertion in 14. Defer binary transfer until a scoped upload, retention and revocation contract exists. A phone URL cannot name a controller file. |
| New thread, recent sessions and folders, host search, project index, directory browsing, inherited defaults, worktree, idle or first prompt (`NewThreadPane`, `NewThreadSuggestions`, `LaunchTarget`, `ProjectFinder`, `SessionLaunch`) | Reviewed idle or prompted start, host and folder picker, runtime options, live thread links and in-memory drafts | Keep execution and shared-worktree overrides on Mac. |
| Framework lane role and reference, command output, elapsed and exit status, step replies, results, commits, links and notes (`SessionLaunch`, `LaneDetail`) | Grouped rows, summary and peek | Start configured roles in 20. Show sanitized results and status in 25. Keep arbitrary execution, raw argv and local log access on Mac. |
| Runtime, account, model, provider, custom model, effort, context window/limit and pending apply (`ComposerBar`, `LaunchOptions`, `ModelPickers`) | Session settings with reviewed live changes | Add New Thread choices in 18. |
| Lane role selector and tier metadata (`SessionLaunch`, `Model.swift`). The Mac has no standalone tier editor in this revision. | Absent | Derive the launch tier picker in 18 from `tiers ls` and `role ls`. Preserve service order and role defaults. Send only explicit filters so the controller can select a usable option. Keep [tier administration](protocol.md#models-and-tiers) on the controller. |
| Providers/BYOM, add, test, fetch models, use model, replace key and remove (`ProvidersSettings`) | Absent | Select configured provider/model pairs in 18 and 22. Show host availability in 21. Keep endpoint setup, probes, keys and removal on the credential-owning host. |
| Accounts, defaults, sign-in, limits, usage by account and machine, reset times and switch on exhaustion (`AccountsSettings`, `UsageModel`, `UsageView`) | No usage view | Show plan windows, freshness and signed-out state in 21. Offer wait or deliberate account switch in 22. Leave provisioning, login, deletion and machine defaults on Mac. |
| Asked decisions, context, recommendation, alternatives, custom reply, accept all, moving answers and uncertain resolution (`DecisionsView`, `Store`) | Needs you lists individual asks, exact text replies and moving/unknown states | Improve attribution and recovery in 05. Keep resolution after terminal inspection on Mac. No bulk answer or delayed send on a phone. Filing an ask is a caller workflow in the CLI. |
| Host enrollment and settings proposals, affected scope, checks and approval (`DecisionCard`, `HostSetup`) | No action-specific handling. Plain text cannot express an explicit apply. | Show the impact and hand off in 05. Machine deployment and executable configuration require full controller review. |
| Managed blocking dialogs, screen tail, fingerprinted choice, permission, question, trust, login, picker, bypass and adoption (`DialogCard`, `ThreadActions`) | Blocked sessions, explanatory text and computer handoff | Add reviewed single permission/question choices in 06–07. Keep trust and bypass changes, credentials, conversation pickers and unmanaged panes on the computer. |
| Title/reset, session details, copy name, stop, restart, close, undo, history, resume and forget (`UnitSheets`, `UnitActions`, `DetailPanes`) | Titles, state, archive browsing and resume | Add reviewed lifecycle actions in 24 and copy/details in 25. Keep permanent deletion on Mac. |
| Manual context refresh, automatic nudges and cooldown (`ShellActions`, `Sidebar`) | Reviewed refresh and automatic nudge controls | Require separate controller permissions and a current managed session. |
| Host add/check/rename/remove, slots, permissions preview and apply, Doctor, reap, move preflight, drag, progress, retry, rollback and evacuation (`HostsSettings`, `PermissionsSheet`, `Moves`, `Evacuate`) | Host label, slots, permissions, errors and moving state | Read health, move destination and recovery hints in 25. Leave machine configuration, power monitoring and cross-host recovery on Mac because they affect other sessions and machines. |
| Ghostty attach, surface reuse, shell, other terminals, pane details, adoption and reparenting (`TerminalSurfaces`, `TerminalGate`, `Sidebar`) | No terminal | Keep these on Mac. They require interactive TTY ownership and unstructured keystrokes beyond the managed-session API. |
| Local explorer, watches, preview/pinned tabs, text, Markdown, images, PDF, find, external open and Finder (`Explorer`, `ViewerStore`, `FileViewerPane`) | No file browser | Copy host paths in 25. Folder suggestions do not grant file access. Even the [Mac viewer](file-viewer.md) lacks remote content transport. |
| General, appearance, themes, icon, zoom, title policy, defaults, framework settings/validation, About (`SettingsView`, `FrameworkSettings`, `TitleSettings`) | Phone settings, appearance, alerts, version, help, diagnostics and privacy cover | Dynamic Type and Reduce Motion follow system settings. Dock icon, login, tmux hosting, CLI install and host policy remain desktop concerns. |
| [Notification](notifications.md) classes, pause, withdrawal, low memory, outage and click-to-focus (`Notifier`, `NotificationPolicy`) | In-app Needs you badge only | Use opt-in foreground notices and typed destinations in 27. Background push needs separate infrastructure and device enrollment. |

### Connection and module ownership

The phone talks to one trusted controller. The operator starts the [companion](mobile.md)
behind a private HTTPS proxy. The iOS session sends a bearer token to that origin only.
`crates/airship/src/mobile/http.rs` validates HTTP, authentication and exact fields and
constructs an allowlisted `Invocation` with client `app`. `mobile/mod.rs` rechecks the
token, bounds work to four active requests, 45 seconds per operation and 2 MiB per
response, then uses `client::request_envelope` over private service IPC. The service
verifies the caller. `bridge_routes.rs` resolves host selection, `bridge_service/`
handles local routing, authenticated SSH delegation, deadlines and partial fan-out.
`bridge.rs` relays service bytes and `bridge_watch.rs` handles service watch frames.
The phone never opens SSH, a service socket or a PTY. The optional
`GET /v1/status/stream` repeats authenticated status snapshots as NDJSON. The app
uses the request/response operations above.

The Swift package and native app target share the following responsibilities.

| Owner | Responsibilities |
|---|---|
| Core transport (`Client`, `Wire`, `Keychain`, `DemoTransport`) | Closed request definitions, bounded decoding, receipt validation and credential isolation. Missing capability flags mean the original five operations only. New operations require operator opt-in enforced by the controller. Never pass arbitrary command text through the bridge. |
| Core connection (`MobileStore`) | Own foreground lifetime, current generation, partial host retention and write serialization. Keep per-host reads independent, cancellable and bounded. Reject late results after connection replacement. |
| Core sessions (`SessionDirectory`, `SessionListState`) | Build one directory when host data changes. Prefer host plus `unit_id` for selection, drafts, peek and send. Fall back to a validated host/name on legacy snapshots. A native send receipt may return the current name. Disable ambiguous rows. Search reveals ancestors without changing disclosure or the inbox count. |
| Core conversation and inbox | Bind input to unit and conversation revision, validate launch at submission and keep decision IDs host-scoped. Own transcript windows, text preparation, queue revisions, dialog fingerprints and recovery reducers. Never replay uncertain writes. |
| Core launch, usage and alerts | Merge host catalogs, validate choices, format limits against an injected clock and deduplicate foreground events. Hold no runtime credentials. |
| `ios/App` | Bind Core state to native tabs, split views, sheets and accessibility. Keep focus, scrolling and system integration here. Register every new view in the Xcode source phase. |
| `ios/Tests/AirshipMobileCoreTests` | Register behavioral checks in `Checks.swift`. Exercise real decoding with injected transports, credentials and synthetic fixtures. Keep project checks and SwiftUI syntax parsing in `Scripts/check.sh`. |

### Ordered implementation plan

Run `gh issue view 55` in the repository for the full sequence of GitHub issues.
Each issue includes a change budget below 1,000 lines, headless acceptance checks and
its Xcode follow-up. Compile UI changes on an Xcode host before release. Shared package
changes also run through the integrated app build in 29.

| Slice | Issue | Deliverable | Later iOS compile |
|---|---|---|---|
| 01 | #55 | Build the shared session directory and grouped navigation | Yes |
| 02 | #56 | Require explicit controller opt-in for additional bridge operations | Bridge only |
| 03 | #57 | Centralize typed companion requests and feature availability | With 29 |
| 04 | #58 | Bind composer delivery and drafts to a conversation | Yes |
| 05 | #59 | Separate operator asks, proposals and runtime blockers | Yes |
| 06 | #60 | Add fingerprint-checked managed dialog replies to the bridge | Bridge only |
| 07 | #61 | Review and answer a single runtime dialog on iPhone | Yes |
| 08 | #62 | Expose bounded transcript pages over the companion bridge | Bridge only |
| 09 | #63 | Build a bounded conversation timeline in Core | With 29 |
| 10 | #64 | Prepare selectable chat text, code and diffs in Core | With 29 |
| 11 | #65 | Make structured chat the default session detail | Yes |
| 12 | #66 | Find messages and search retained conversation history | Yes |
| 13 | #67 | Surface the server queue and revision-checked edits | Yes |
| 14 | #68 | Add composer commands, interrupt and explicit text sharing | Yes |
| 15 | #69 | Provide safe launch, project and account snapshots | Bridge only |
| 16 | #70 | Resolve New Thread suggestions from cached catalogs | With 29 |
| 17 | #71 | Choose a host and browse project folders on iPhone | Yes |
| 18 | #72 | Pick runtime, account, tier and provider-aware models | Yes |
| 19 | #73 | Start one reviewed thread through the companion bridge | Yes |
| 20 | #74 | Launch a configured framework lane with a reference | Yes |
| 21 | #75 | Show usage and BYOM availability by host and account | Yes |
| 22 | #76 | Review live model, account and context changes | Yes |
| 23 | #77 | Browse recent history and resume an archived thread | Yes |
| 24 | #78 | Manage conversation titles and session lifecycle | Yes |
| 25 | #79 | Inspect hosts, moves and lane results | Yes |
| 26 | #80 | Offer explicit context refresh and automatic nudge controls | Yes |
| 27 | #81 | Route foreground alerts and quick navigation | Yes |
| 28 | #82 | Finish phone settings, onboarding and connection diagnostics | Yes |
| 29 | #83 | Verify the integrated phone workflow and release build | Release gate |

## Paid connectivity alternatives

These are operator choices for a future connection layer. Billing, subscriptions,
accounts, hosted relays, push delivery and infrastructure provisioning are deferred.
No provider is configured or purchased by the app.

| Option | Cost model and tradeoffs |
|---|---|
| Tailscale paid tailnet + Serve | [Seat-based plans](https://tailscale.com/pricing) add team policy and administration. Private reachability fits the current client, but requires the separate iOS VPN app and tailnet membership. Relay routing is managed by Tailscale; the Airship bridge still requires its token. |
| ngrok paid HTTPS tunnel | [Hobbyist and pay-as-you-go plans](https://ngrok.com/pricing) charge a base amount with usage allowances or overages. A stable HTTPS endpoint can avoid a phone VPN, but creates public ingress and places the provider in the HTTP trust path. Free endpoints can show an interstitial, which this JSON-only client cannot use. Disable request inspection/capture and never use request replay for operator writes; ngrok's [inspection documentation](https://ngrok.com/docs/gateway/agent/web-inspection-interface/) describes that replay capability. |
| Cloudflare Tunnel + Access | [Zero Trust plans](https://www.cloudflare.com/plans/zero-trust-services/) provide managed identity and policy. A tunnel removes inbound-port exposure, but the edge and identity setup add another trust and operating boundary. Access browser redirects and its [service-token headers](https://developers.cloudflare.com/cloudflare-one/access-controls/service-credentials/service-tokens/) do not fit this URL-plus-bearer client as supplied. A separately reviewed gateway or explicit authentication design would be required; do not bypass Access to make it connect. |

A hosted Airship relay would also need device enrollment, token rotation/revocation,
tenant isolation, abuse limits, clear data retention, and a delivery protocol that can
resolve uncertain writes. Those requirements should be designed before selling access.
The phone has no terminal emulation, host administration, runtime installation,
background polling, push notification service or subscription implementation. Trust,
login and persistent permission changes remain tasks for the operator's computer.

Current answer delivery may succeed with `delivery:"unconfirmed"` and decision status
`delivery_unknown`. The companion keeps the card and draft, disables repeat submission,
and displays “Confirming answer…” during `delivery_pending`, then “Check Terminal”.
A `decision_delivery_unknown` refusal is also uncertain. Inspect Terminal; explicit
resolution uses the current CLI's `decisions resolve --operator` command. The bridge
exposes no resolve route. A later confirmed status/inbox read removes the card normally.
