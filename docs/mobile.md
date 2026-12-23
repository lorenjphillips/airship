# Mobile companion bridge

The optional bridge lets a native HTTPS client read host status, inspect a unit's last 100
lines, send a queued message and answer one decision. Start it explicitly from an operator
shell on the controller. Agents must not start it or claim operator authority.

```sh
airship mobile serve --operator --https-origin https://controller.example --port 8765
```

The bridge stays in the foreground and listens only on `127.0.0.1:8765`. It does not install a
service or enable login startup. Ctrl-C or SIGTERM closes the listener and drains bounded
requests; restart it explicitly when needed. `--dry-run` shows the plan without writing a
token or opening a port. Keep the bridge on the machine that holds the host inventory.

Put an operator-configured trusted HTTPS reverse proxy in front of that loopback address.
Use its actual HTTPS origin for `--https-origin`. Forward HTTP/1.1 to loopback. Preserve
Authorization, request method, path, query and body. Forward Host as that origin's authority or
`127.0.0.1:8765` / `localhost:8765`. Do not strip Origin or browser fetch metadata: the bridge
uses them to refuse browser requests. Disable proxy access logging of credentials/bodies,
upstream retries and redirects. Forward JSON with a single Content-Length, disable response
buffering for the stream and set the proxy's response timeout above 50 seconds. TLS,
tailnet access control and proxy configuration belong to the operator.

For an existing Tailscale installation, its [Serve reverse proxy](https://tailscale.com/docs/reference/tailscale-cli/serve)
can provide tailnet-only HTTPS. In a separate operator terminal, configure a foreground proxy:

```sh
tailscale serve --https=443 http://127.0.0.1:8765
```

Use the HTTPS origin Serve reports for the bridge and client. Serve requires HTTPS/certificate
support enabled for the tailnet; follow its official setup instructions. The bridge never
runs Tailscale commands. Keep sharing private to the intended tailnet operators.

A missing `$AIRSHIP_HOME/mobile.token` is generated using 32 random bytes and written atomically
with mode 0600, under the private Airship home. Transfer its contents to the native client
through an operator-controlled channel; the CLI never displays the credential. Configure the
client with that token and the HTTPS origin, store the token in Keychain, and disconnect
explicitly to remove saved credentials. The client accepts HTTPS only and rejects redirects.
To revoke all copies, stop every listener using this home, remove `mobile.token`, then restart
and reconnect with the new token. Existing group/world-readable files, links and malformed
tokens are refused. Disconnect only removes the saved credential on that phone. Revocation
cannot undo a write already dispatched.

## Operator authority and feature groups

Every bearer has operator access to all six paths below, including send and answer, plus
every optional route enabled on that listener. There are no per-device scopes. Enabling
a group extends authority to existing token holders too. Rotate the token before widening
access if those holders should no longer connect.

By default the bridge allows only the six paths in the [request contract](#request-contract).
An operator can repeat `--enable GROUP` at startup, for example
`--enable transcript --enable launch-read`.
The `transcript` group grants access to conversation history, including retained
sessions and full event text. The `launch-read` group grants access to launch, project
and account snapshots. Directory listing has a separate [folders-read](#folder-browsing) permission.
The `conversation-send` group grants access to guarded sends.
Use `--enable usage` for account limits and token spend, and `--enable providers`
for BYOM availability and roster IDs. Each works independently.
The independent `dialog-read` and `dialog-reply` groups grant
[dialog review and choice](#managed-dialogs).
The `queue-write` group lets every bearer edit, cancel, dismiss and reorder queued input.
Unknown names and wildcards are rejected. A dry run lists each supplied name once
under `requested_groups`. With `--json`, the `listening` event shows both the requested
groups and the active `mobile_capabilities`. Check these flags before upgrading. Newly
implemented routes in a requested group become available at the next start. Restart
without the flag to withdraw the group. The bridge refuses disabled paths before
service dispatch.

Both `GET /v1/status` and every status stream frame include a top-level
`"mobile_capabilities":[]` on the `airship/v1` envelope. The array contains only
requested groups with implemented routes. Treat missing `mobile_capabilities` as
an empty list and ignore unfamiliar names. Mobile status keeps the CLI status
schema and command. Even when inspection is disabled, the bridge filters each
unit’s `result` as described under [Inspection](#inspection) and removes
`error.details.data`. Service authorization still applies to each operation.

## Conversation search

`--enable search` lets every bearer search retained conversations across all
hosts, including titles and text from closed sessions. It exposes snippets
even without transcript access. Use `POST /v1/search` with a JSON body such
as `{"query":"basil"}`. For the next page, send the identical query and the
opaque `before` value from the previous response. Keep both out of URLs.
The bridge accepts only these fields, a nonblank query of up to 256 Unicode
scalars without NUL, and an optional nonblank printable ASCII cursor
up to 24 KiB. The 32 KiB body limit also applies.

The bridge passes the literal query to
[`search --host all --limit 30`](protocol.md#conversation-search-and-stable-context-anchors)
through the service. Only `before` advances the snapshot. An incomplete page
can report indexing progress or partial host failures. Opening a hit also
requires [transcript access](#transcript-pages).

## Inspection

With `--enable inspect`, `GET /v1/host-status?host=ID` reads status for one
inventory host. `GET /v1/lane-result?target=HOST%3AUNIT_ID` uses the authorized
`show` read for one managed lane. Status can lack a framework runner’s finish
receipt. The service checks the current launch’s recorded `_finish` step on
demand. The bridge rebuilds the response with unit and launch IDs, exit code,
finish time and a limited result. It discards execution inputs, paths, logs,
arbitrary data, warnings and raw errors.

Mobile status and lane reads limit each result list to 16 entries. They retain
status, summary, hexadecimal commits, plain HTTPS links without credentials,
query or fragment, and blocked, assumed and denied notes. Text fields allow
512 characters per part. Path-like text, common credential markers and command
options are suppressed. Raw denial commands become a Mac review hint.
Treat recorded prose as sensitive even after filtering.

## Archived sessions

Status already includes up to 20 closed sessions per host. Two independent opt-ins
extend that access for every bearer. Each accepts one inventory host. Both use
the service's normal authorization, deadline and response size limits.

* `--enable history-read` allows `GET /v1/history?host=box-a`. The bridge runs
  `history ls --host box-a --limit 100` and returns the newest records, including
  folder paths and saved session metadata. Clients cannot change the limit.
* `--enable history-resume` allows `POST /v1/history/resume` with exactly
  `{"host":"box-a","id":"h-123456abcdef","name":"garden"}`. This starts a runtime
  using the saved launch settings via `history resume h-123456abcdef --host box-a --as garden`.
  The ID must be `h-` and twelve lowercase hexadecimal digits. The name must be
  a valid unit name. Inspect uncertain operations on the controller before trying again.

The bridge has no history deletion route.

## Start a thread

`--enable start` lets every bearer launch interactive sessions on a selected host,
including with Full Access when that is the host policy. Read groups grant no
start permission. Each `POST /v1/start` submits one `start` through the service.
The service checks authorization, runtime settings, folder and capacity.

```json
{"host":"box-a","role":"agent","cwd":"~/Garden","idle":"yes","request_id":"0123456789abcdef0123456789abcdef"}
```

Use one inventory host, `agent` or `orchestrator`, and the same path syntax and
byte limit as [folder browsing](#folder-browsing). Supply exactly one of
`"idle":"yes"` or a nonblank `prompt` of up to 16 KiB, sent verbatim. Optional
strings are `worktree` (only `yes`), `runtime`, matching `runtime:name` in `account`,
`tier`, `model`, `provider` with a model (empty for native) and `effort`.
The [schema](../crates/airship-protocol/data/schemas/mobile.json) lists limits.
No other fields or query parameters are accepted.

Generate 32 lowercase hex digits per request. The bridge derives the unit name
`thread-<request_id>`. The service can return the original unit for a repeated ID
even if arguments change. Never reuse an ID for a different launch or retry
automatically. Check status and the host after an uncertain result.

## Launch snapshots

`--enable launch-read` grants every bearer access to these additional GET requests.
These include project paths, account names and usage. Enable the group only if that
information can be shared with every connected device.

| Request | Service read | Response data |
|---|---|---|
| `/v1/launch-options` | `launch-options --host all` | `hosts` with reachability, accepted roles, capacity, roster time, recent choice and agents with installation, sign-in, account, provider, model, optional context window and effort choices and defaults, plus `truncated_hosts` |
| `/v1/projects` | `projects --host all` | `projects` with host, name, path, repository, branch, last use, use count and recent choice, plus `truncated_hosts` |
| `/v1/accounts?host=box-a` | `accounts ls --host box-a` | `accounts` with runtime, ID, name, default and sign-in state, optional plan, usage windows, observation and reset times and exhaustion time, plus optional `complete` |

Both account reads pass `complete` through. When it is false, some usage was not read, so a missing
window or limit is not a fresh reading. An absent `complete` means true.

Accounts require exactly one concrete host. Key accounts by envelope host and full
account ID. Missing limits or sign-in state mean unknown. Invalid plan or usage
percent values are returned as null. For fan-out reads retain
successful rows on `partial` and check `error.details.hosts` for failures. Launch rows
also carry per-host errors. Rows with a valid host ID and malformed fields are reported
as `internal` errors for that host. The bridge replaces diagnostics with generic messages and
registered codes and omits warnings, runtime homes, email, secrets, raw configuration
and command lines. The [mobile schema](../crates/airship-protocol/data/schemas/mobile.json)
defines all three projected envelopes.

Each listener caches up to eight successful projections in memory for five seconds,
keyed by command and host. Concurrent requests for the same key share the in-flight
result, including partial results and failures.
Only a request for that snapshot can trigger a read. Status polling never refreshes
catalogs. The bridge never requests `--refresh` or starts a service. The service can
populate its own catalog cache during normal reads.

The bridge accepts up to 128 hosts per list and splits the launch and project byte
budgets evenly among represented hosts. It keeps up to 256 projects per host in service
order. Both responses list hosts with omitted rows in `data.truncated_hosts`. Malformed
or oversized responses that cannot be projected within the 2 MiB limit return HTTP 502.

## Framework catalog

Enable `framework-read` separately to expose two controller reads through the same
bounded snapshot cache. Neither accepts a query or request body.

| Request | Service read | Response data |
|---|---|---|
| `GET /v1/roles` | `role ls` | Role names, kinds, summaries, runtime and tier defaults, reference and flag descriptions and unattended requirements |
| `GET /v1/tiers` | `tiers ls` | Framework default, effective order, role mappings, per-runtime defaults, ordered options, sources and tier warnings |

Every bearer can see the listed role and model metadata. The bridge projects these
fields without controller settings, runtime homes or credentials. Options keep their
service order. Edit tiers and provider configuration on the controller.

## Framework lanes

`--enable lane` grants each bearer permission to start a configured framework lane.
The role can run programs, change files or publish results under the host's policy.
Enable it only for trusted operators. The catalog read permissions alone grant no launches.

`POST /v1/lane` accepts a flat JSON object of strings such as
`{"host":"box-a","role":"inspect","ref":"42","tier":"review","prompt":"Check spacing"}`.
Provide one explicit host and an advertised lane role with no custom flags. Include
a single-line `ref` (1–256 UTF-8 bytes, no surrounding whitespace or leading dash)
for issue, PR and text roles. Omit it for roles with reference type `none`.
Optional nonblank `prompt` text is limited to 16 KiB. Supply the effective `tier`
when the role has a default. Optional `model` and `provider` must appear together
and match an ordered option in that tier. An empty provider selects native models.

Within the operation deadline the bridge reads the current role and tier lists,
checks the reference pattern and selections, then submits only `lane` through the
normal service. There is no `lane run`, arbitrary argv, script or permission override.
A timeout can mean a launch succeeded. Inspect status before any new request.

## Folder browsing

`--enable folders-read` lets every bearer list directories accessible to the service
account on a selected machine, including paths outside its home. The bridge returns
folder names and paths, repository and symlink flags, home, canonical path and parent.
It reads no file contents. The bridge runs the operator-only `folders` command on the selected host.

`GET /v1/folders?host=box-a&path=~&prefix=&limit=40` requires exactly these four
fields. Supply one concrete host, an absolute path or home shortcut (`~` or `~/…`,
512 UTF-8 bytes maximum), a case-insensitive name prefix (empty allowed, no slash,
128 bytes maximum) and a decimal count from 1 to 100. Percent-encode values once.
Control characters are refused. The service stops scanning after 20,000 entries or
two seconds. Check `data.truncated` and partial errors before treating a list as
complete. Narrow the prefix to find omitted names.

## Request contract

Every request requires `Authorization: Bearer <token>`. Tokens in URLs, cookies and other
headers are not accepted. The bridge has no access log, CORS or browser UI. Host is allowlisted;
any Origin or Sec-Fetch header is refused. HTTP is a loopback upstream protocol, never a
mobile connection URL. Forwarded identity headers grant no authority.

| Request | Existing CLI operation |
|---|---|
| `GET /v1/status` | `status --host all --json` |
| `GET /v1/status/stream` | Repeated authenticated `status --host all --json` reads |
| `GET /v1/decisions` | `decisions ls --host all --json` |
| `GET /v1/peek?target=box-a%3Aplanner` | `peek box-a:planner --lines 100 --json` |
| `POST /v1/send`, JSON `{"target":"box-a:planner","text":"..."}` | `send box-a:planner --queue --text=... --json` |
| `POST /v1/answer`, JSON `{"host":"box-a","id":"d-123456abcdef","text":"..."}` | `answer d-123456abcdef --host box-a --operator --text=... --json` |

With `conversation-send` enabled, `POST /v1/conversation/send` accepts exactly four strings.

```json
{
  "target": "box-a:u-0123456789abcdef0123456789abcdef",
  "launch_id": "abcdef0123456789abcdef0123456789",
  "conversation_revision": "0",
  "text": "Continue the review"
}
```

Use the host-qualified `unit_id`, `launch_id` and unsigned decimal revision from status.
The bridge passes these to `send --queue` with `--launch-id` and `--conversation-revision`.
The service checks both before queue acceptance. A changed conversation can return
`busy`. Refresh and review the target before submitting again. The response command
remains `send`. The original `/v1/send` stays available and has no such checks.

With `--enable unit-commands`, a bearer can read runtime commands, skills, hints
and the working directory for one managed unit. Use
`GET /v1/unit-commands?target=box-a%3Au-0123456789abcdef0123456789abcdef`.
The only selector is a host-qualified unit ID. Discovery uses the service cache.
The route accepts no forced refresh, command text or arguments.

Separately, `--enable interrupt` permits `POST /v1/interrupt` with the same
`target`, `launch_id` and `conversation_revision` strings. Include `turn_id` from
working status when available to reject a later turn in the same conversation.
The service checks the conversation and working state. The result is
`interrupted` or `not_working`. The session stays open. An `interrupt_timeout`
requires inspection before a new request. Neither group provides file transfer,
draft placement in Terminal or arbitrary keystrokes.

Enable each context change independently. Both require the same three strings
`target`, `launch_id` and `conversation_revision` as a guarded send and a live
managed session with `caps.refresh`. In-place adoptions are ineligible.

* `--enable refresh` permits `POST /v1/refresh` with only those fields. This requests
  compaction or a handoff and context replacement. The service checks cooldown and
  refresh phase. A delivery receipt can still indicate queued input.
* `--enable auto` permits `POST /v1/auto` with an additional `state` string of
  `on` or `off`. This also affects automatic restarts and refreshes. The service
  refuses a guarded request if that state is already set.

With `--enable live-settings`, every bearer can change live sessions and interrupt work.
Both POST routes require the same string `target`, `launch_id` and `conversation_revision`
as guarded sends. The owning service checks these at admission. Guarded changes require
a live session without an outstanding settings change.

| Route | Additional string fields | Command |
|---|---|---|
| `/v1/set` | `apply` of `idle` or `now` and at least one of `model` paired with `provider` (empty for native), `effort`, `ctx_limit` | `set` |
| `/v1/restart` | `account` as `runtime:name` | `restart --account` |

Immediate apply and account restart require `"interrupt":"yes"`. Idle changes reject
that field. A successful set receipt confirms a pending change. Check status for the
result or a model warning. Never retry an unconfirmed restart automatically.

The following POST routes have independent opt-ins. All require a host-qualified
stable target, launch ID and conversation revision as above, plus `expected_session`
from status (up to 256 characters). Title accepts an empty session before binding.

| Group | Route | Additional string fields |
|---|---|---|
| `session-title` | `/v1/session/title` | One line of `text` (1–120 characters) or `clear` set to `yes` |
| `session-restart` | `/v1/session/restart` | `confirm` set to `restart`, `expected_phase` set to `live` or `stopped` |
| `session-stop` | `/v1/session/stop` | `confirm` set to `stop`, `expected_phase` set to `live`, optional `with_lanes` set to `yes` |
| `session-close` | `/v1/session/close` | `confirm` set to `close`, `expected_phase` set to `live` or `stopped`, optional `with_lanes` set to `yes` |

Use the unit's `phase` from status for `expected_phase`. A runtime can report
`stopped` activity while its process is still live.
Each lifecycle permission can interrupt work. The owning service rejects lanes and
checks the reviewed phase and session at admission. Stop retains the unit. Close
returns the archive in `data.history`. Restart uses the same account and session.
Stop and close refuse with `confirmation_required` while the session has running lanes,
unless `with_lanes` confirms stopping them too.
These routes provide no bulk actions or deletion.

The following optional reads require one inventory host ID and accept no other parameters.

| Group | GET path | Service operation and returned data |
|---|---|---|
| `usage` | `/v1/usage/accounts?host=ID` | `accounts ls` returns account IDs, runtime, name, sign-in state, plan, exhaustion and limit windows, plus optional `complete` |
| `usage` | `/v1/usage?host=ID` | `usage` returns retained session scope, token count and completeness |
| `providers` | `/v1/providers?host=ID` | `providers ls` returns provider IDs, names and key presence |
| `providers` | `/v1/providers/roster?host=ID` | `launch-options` returns cached agents with runtime, account, installation and provider model IDs |

These responses keep the service envelope and project its data to the listed fields.
The bridge drops warnings and replaces diagnostic text and details. Homes, email,
endpoint configuration, header values and credentials stay off these routes.
The [mobile schema](../crates/airship-protocol/data/schemas/mobile.json) defines the four report envelopes.

With `--enable queue-write`, these POST routes require the host-qualified `unit_id`
as `target` and the unsigned decimal string `revision` from `unit.queue`. The queue
revision is separate from the conversation revision.

| Path | Other required fields | Command |
|---|---|---|
| `/v1/queue/edit` | `message_id`, `text` (nonblank, up to 16 KiB UTF-8) | `queue edit` |
| `/v1/queue/cancel` | `message_id` | `queue cancel` cancels pending messages and dismisses `delivery_unknown` messages |
| `/v1/queue/reorder` | `message_ids` (array of 2–20 distinct IDs in desired order) | `queue reorder` |

Message IDs are 1–64 ASCII letters, digits, underscores or hyphens, starting with a
letter or digit. No attachment fields are accepted. The service checks the revision
and [queue rules](protocol.md#conversation-drafts-interruption-and-queue) atomically.
Success returns the updated queue. Read status again on conflict and review the
current queue before another change.

POST requests require Content-Type `application/json` (optionally `charset=utf-8`) and exactly
one Content-Length. Fields are exact: no extra keys, duplicate JSON keys, pane targets, host
fan-out parameters or alternate command flags. Text fields pass to the CLI unchanged,
including Unicode, newlines and leading hyphens. Existing CLI validation still applies;
`answer --text` currently strips trailing whitespace when storing an answer. Send a
recommendation or option as its text, never an index or accept-all.

Responses are the existing `airship/v1` envelopes, including errors and partial data; shapes
are in [the protocol](protocol.md). Completed CLI operations return HTTP 200 even when their
envelope has `ok:false`. Bridge failures return an envelope with HTTP 400/401/403/404/405,
411/413/415/431 or 502. Error text never reflects request headers, bodies or credentials.
Responses disable caching and close the connection. The optional status stream returns
`application/x-ndjson`, one complete existing status envelope per line, at most once per second.
It performs only reads, revalidates the credential before every frame and closes on revocation,
shutdown, disconnect or a stalled client. Clients connect only while in the foreground. No write
is queued for reconnect.

The bridge allows 8 KiB of headers, 64 header fields, a 2 KiB request target, a 32 KiB body,
16 KiB of UTF-8 text and 2 MiB per response or stream frame including capabilities. It allows
5 seconds for the entire request, 45 seconds per operation and 5 seconds to write a response
or frame. Four requests can run concurrently, with four more waiting up to 5 seconds.
Transfer-Encoding, Content-Encoding,
Expect, folded headers and duplicate headers are rejected. Excess concurrent connections
close without executing a command. An untrusted local process can consume these slots; this
is an operator tool on a trusted controller, not an Internet-facing HTTP server.

The foreground bridge uses private service IPC with its actual verified operator process. It executes a request at most once and never retries. A timeout, disconnect, invalid
response or `mobile_outcome_unknown` can occur after a send, answer or dialog choice was applied. Keep that
outcome visible, inspect status/decisions, and require a new deliberate operator action before
sending again. Neither bridge nor client may queue a write for replay on reconnect. There is
no arbitrary command endpoint, terminal emulation, write subscription or host administration.

Current answer delivery may succeed with `delivery:"unconfirmed"` and decision status
`delivery_unknown`. The companion keeps the card and draft, disables repeat submission,
and displays “Confirming answer…” during `delivery_pending`, then “Check Terminal”.
A `decision_delivery_unknown` refusal is also uncertain. Inspect Terminal; explicit
resolution uses the current CLI's `decisions resolve --operator` command. The bridge
exposes no resolve route. A later confirmed status/inbox read removes the card normally.

## Managed dialogs

Enable `dialog-read` to inspect one prompt and `dialog-reply` to choose one option.
Each route returns 404 when disabled. Both require the inventory host and the
stable `unit_id` from status. Names, panes and unqualified IDs are refused.

```http
GET /v1/dialog?target=box-a%3Au-0123456789abcdef0123456789abcdef
```

The `dialog` envelope includes `data.unit_id`, the current name in `unit`, the
`blocked` record, up to 4,000 characters of `screen_tail` for on-demand review,
and `choices`. These are the permitted **one-based** indices into the original
`blocked.options`. Keep their numbering even when an intervening option is unavailable.
A null `blocked` means the dialog closed. Only screen-backed permission and question
menus support review. Leave login, trust, bypass, pickers, free-text responses,
persistent permissions and unfamiliar permission labels on the computer.
A choice that starts with `Yes,` and names something more is also left out, so Claude's question about a new
directory offers only `No, start without it`; add the directory on the computer. An unnumbered menu
whose choices may be one long choice wrapped onto two rows has no `options` and needs Terminal.

Submit this exact set of JSON string fields to `POST /v1/dialog/reply` after review.

```json
{"target":"box-a:u-0123456789abcdef0123456789abcdef","kind":"permission","fingerprint":"0123456789abcdef0123456789abcdef01234567","choose":"1"}
```

Use the reviewed kind and fingerprint and a decimal index from `choices` (1–32).
The service checks the live menu before admission. A changed or closed prompt can
include refreshed evidence in `error.details.current` when reads are enabled.
Require a fresh choice. A confirmed receipt matches the host, unit ID, fingerprint
and numeric `chose`, with `result:"chosen"` and `cleared:true`. Treat
`dialog_unconfirmed`, a lost reply or a mismatched receipt as uncertain. Errors
after admission carry `error.details.outcome:"unknown"` and `retry:false`, except `outcome:"not_attempted"`:
the dialog changed before the key was sent, so review it and choose again.
Inspect Terminal before another action. Never retry automatically or fall back to sending
text, keys or an unguarded dialog command on an older controller.

## Transcript pages

With `--enable transcript`, `GET /v1/transcript?target=box-a%3Aplanner&tail=40`
reads one page through the service as `transcript box-a:planner --tail 40`. A disabled
listener returns 404 after authentication. The bridge never follows a file or accepts
a path, host override, command line or stream option. Treat query strings as private
and disable proxy logging of them.

Supply one host-qualified managed unit name or ID as `target`. Optionally include
`session` to select a specific session (up to 256 UTF-8 bytes, excluding path separators
and the names `.` and `..`). Choose at most one of the following selectors.

| Selector | Service read |
|---|---|
| Omitted | Latest page |
| `before` | Earlier page from the opaque `before` token |
| `after` | New or changed events since the opaque `cursor`, or a fresh page with `reset:true` |
| `around` | Indexed context around an event ID in the current or specified session |
| `full` | One event by ID with text and diff caps lifted |

`tail` defaults to 100 and accepts decimal 1–200 without signs or leading zeroes.
For `around`, it counts up to 100 context events in addition to the anchor. Omit
`tail` for `full`. Cursor values allow 1024 bytes and event IDs allow 512 bytes.
Use literal field names once each and percent-encode UTF-8 values. The bridge decodes
once, preserves plus signs and spaces, and rejects blank values and control characters.
For example, send `a+/=&` as `a%2B%2F%3D%26`. Limits count decoded bytes except for
the overall 2 KiB request target.

The [transcript envelope](protocol.md#81-structured-transcripts) preserves event IDs,
truncation flags, warnings, partial failures and unavailable reasons. An error raised
before the controller forwards the read names the controller as `host` and carries no
page data. Any other mismatched reply host, a mismatched selected session, a timeout
or a response over 2 MiB produces HTTP 502 without page data. Reduce `tail` for large
pages. If a single `full` response exceeds 2 MiB, read that event on the computer. The
bridge cannot split an individual event.
