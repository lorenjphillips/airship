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
Use its actual HTTPS origin for `--https-origin`. The proxy must preserve Authorization,
request method, path and body, and forward Host as either that origin's authority or
`127.0.0.1:8765` / `localhost:8765`. Do not strip Origin or browser fetch metadata: the bridge
uses them to refuse browser requests. Disable proxy access logging of credentials/bodies,
upstream retries and redirects. Set the proxy's response timeout above 50 seconds. TLS,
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
To revoke all copies, stop the bridge, remove `mobile.token`, then restart and reconnect with
the new token. Existing group/world-readable files, links and malformed tokens are refused.
Anyone who holds the token can perform the five operations below with operator authority.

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

POST requests require Content-Type `application/json` (optionally `charset=utf-8`) and exactly
one Content-Length. Fields are exact: no extra keys, duplicate JSON keys, pane targets, host
fan-out parameters or alternate command flags. Both text fields pass to the CLI unchanged,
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

Limits: 8 KiB headers, 64 header fields, 2 KiB request target, 32 KiB body, 16 KiB UTF-8 text,
2 MiB response output, 5 seconds to receive the entire request, 45 seconds per operation, four
concurrent requests and four queued connections. Transfer-Encoding, Content-Encoding,
Expect, folded headers and duplicate headers are rejected. Excess concurrent connections
close without executing a command. An untrusted local process can consume these slots; this
is an operator tool on a trusted controller, not an Internet-facing HTTP server.

The foreground bridge uses private service IPC with its actual verified operator process. It executes a request at most once and never retries. A timeout, disconnect, invalid
response or `mobile_outcome_unknown` can occur after a send or answer was applied. Keep that
outcome visible, inspect status/decisions, and require a new deliberate operator action before
sending again. Neither bridge nor client may queue a write for replay on reconnect. There is
no arbitrary command endpoint, terminal emulation, write subscription or host administration.

Current answer delivery may succeed with `delivery:"unconfirmed"` and decision status
`delivery_unknown`. The companion keeps the card and draft, disables repeat submission,
and displays “Confirming answer…” during `delivery_pending`, then “Check Terminal”.
A `decision_delivery_unknown` refusal is also uncertain. Inspect Terminal; explicit
resolution uses the current CLI's `decisions resolve --operator` command. The bridge
exposes no resolve route. A later confirmed status/inbox read removes the card normally.
