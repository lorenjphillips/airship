# Airship for iOS

`ios/AirshipMobile.xcodeproj` is a small native SwiftUI client for an existing Airship
controller. It supports connecting, host status, recent session output, queued messages,
individual decision answers, and disconnect. It includes an interactive, service-free demo.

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
transport. Send a message, answer a decision, and use **Connection → Offline demo** to
inspect stale data and disabled writes. Demo launch and previews do not access Keychain,
start services, or run the CLI.

The Foundation, Observation and Security package has no downloaded dependencies. Its
regression runner works with command line Swift 6, including Command Line Tools installations
without XCTest:

```sh
AIRSHIP_TEST_NO_SERVICES=1 sh ios/Scripts/check.sh </dev/null
```

The script creates throwaway `HOME` and `AIRSHIP_HOME`, sets
`AIRSHIP_TEST_NO_SERVICES=1`, closes stdin, applies subprocess timeouts, and limits Swift
to two compiler jobs. It compiles and runs the networking, model, Keychain-adapter and
connection-state checks, parses the SwiftUI sources, and validates project metadata.
Keychain checks use an injected fake; they never open a real Keychain. No test starts an
HTTP listener, runtime, native service, installed app or simulator.

**Unsigned simulator SDK compilation, including the asset catalog, has been verified.**
Device compilation, signing and device UI validation remain unverified. Swift source
parsing and project validation alone do not replace an iOS build. A machine with the
required Xcode can perform an unsigned device compilation with:

```sh
xcodebuild -project ios/AirshipMobile.xcodeproj -scheme AirshipMobile \
  -configuration Debug -destination 'generic/platform=iOS' \
  -derivedDataPath /tmp/airship-ios-derived -jobs 2 CODE_SIGNING_ALLOWED=NO build
```

That command is a follow-up check, not part of the local check script. It does not run
the app. Before distribution, verify the demo on narrow and expanded Duo layouts and
ordinary iPhone widths, both appearances, all supported orientations, large accessibility
text, VoiceOver, hardware keyboard navigation, and Reduce Motion. Check folding while a
session or answer draft is open, keyboard avoidance, offline recovery and disconnect
during a pending write. An operator-configured bridge integration also needs a separate
device check; local tests use synthetic responses only.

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
closes the attempted connection. **Connection → Disconnect** cancels requests, clears
in-memory host/output/action state, and deletes that Keychain item. If deletion fails,
the connection is still closed and **Forget saved connection** remains available with
an explanation. The demo leaves any previously saved connection alone.

## Wire contract and delivery

All results reuse the `airship/v1` envelope and optional-tolerant data fields from
[`protocol.md`](protocol.md) and `app/Sources/Airship/Model.swift`. The app requires a
valid envelope schema, success flag and matching command. It keeps useful partial read
data, labels unreachable hosts and disables their writes. A failed poll retains the
last snapshot with a visible offline state; failed inbox reads retain decisions and
disable answers until the inbox is current again. Partial inbox reads use the bridge's
`error.details.hosts` to retain failed hosts' last known decisions and pause their answers;
successful hosts remain usable. If those host identities are unavailable, answers pause
for the whole inbox until a complete read succeeds.

| Request | Existing command behind the bridge |
|---|---|
| `GET /v1/status` | `status --host all` |
| `GET /v1/decisions` | `decisions ls --host all` |
| `GET /v1/peek?target=host%3Aunit` | `peek host:unit --lines 100` |
| `POST /v1/send` with `{"target":"host:unit","text":"…"}` | `send host:unit --text … --queue` |
| `POST /v1/answer` with `{"host":"host-id","id":"decision-id","text":"…"}` | `answer decision-id --host host-id --operator --text …` |

Every request carries `Authorization: Bearer …`. Requests use an ephemeral session with
no cookies, cache or stored URL credentials. Responses are bounded to 4 MiB, requests
allow 55 seconds of inactivity and 65 seconds total so the bridge can report its bounded CLI result, and message input is limited to the bridge's 16 KiB of UTF-8 text
and 32 KiB encoded JSON body (including escaping and field names). Null characters are
rejected before submission. Unit targets are qualified with their inventory host; tmux
pane targets are never sent as unit names. Writes require a recognized delivery receipt;
an empty or mismatched receipt leaves delivery unconfirmed.

Recommendation and option controls copy the exact source text into the answer field.
**Send answer** submits that text without client-side trimming or paraphrasing. The existing
CLI's `answer --text` strips trailing whitespace when storing the answer, including when
the submitted text came from a recommendation or option. Leading whitespace is preserved.
There is no accept-all, client outbox or automatic write retry. **Queued** means the server
accepted delivery for a later ready point. If a write times out, is cancelled after submission, or has an
unreadable/uncertain response, the draft stays and another send is blocked until the
operator checks output or decision status and explicitly chooses **I've checked**. A
new write still requires pressing Send. Drafts stay in connection-scoped memory, keyed by
session or decision and host, across selection changes and foreground transitions. A confirmed
write clears a draft only if its UTF-8 bytes still match the submitted text. Failures and
unconfirmed writes preserve it. Disconnect or connection replacement discards drafts and
feedback; drafts are never saved to disk.

Status and decisions are polled about every five seconds while active; the visible
session's recent output follows the same cadence. Backgrounding cancels polling and
in-flight networking, marks pending writes unconfirmed, and covers the UI for the app
switcher. Foregrounding creates a new session and refreshes reads. Connection generations
prevent late completions from crossing disconnect/reconnect boundaries. A read begun
before an acknowledged answer cannot restore that decision to the inbox.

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
The first slice has no terminal emulation, host administration, remote runtime startup,
background polling, push notification service or subscription implementation. Runtime
permission/trust/login dialogs remain tasks for the operator's computer.

Current answer delivery may succeed with `delivery:"unconfirmed"` and decision status
`delivery_unknown`. The companion keeps the card and draft, disables repeat submission,
and displays “Confirming answer…” during `delivery_pending`, then “Check Terminal”.
A `decision_delivery_unknown` refusal is also uncertain. Inspect Terminal; explicit
resolution uses the current CLI's `decisions resolve --operator` command. The bridge
exposes no resolve route. A later confirmed status/inbox read removes the card normally.
