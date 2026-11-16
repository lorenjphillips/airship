# Synthetic previews

These images are rendered by Airship's preview environment. They contain neutral hosts and example data, with no live agents. `Terminal-dark.png` uses Ghostty's in-memory backend and starts no shell or CLI.

Render everything (every screen × light/dark × small/large) into a directory:

```sh
Preview/render-all.sh /path/to/out            # from app/; add --no-build to skip swift build
Preview/render-all.sh --screens main,permissions --sizes large /path/to/out
```

Render one screen by hand, resolving the executable with `swift build --show-bin-path`:

```sh
AIRSHIP_MOCK=1 AIRSHIP_PREVIEW=1 AIRSHIP_PREVIEW_SCREEN=main AIRSHIP_APPEARANCE=dark AIRSHIP_SIZE=default \
AIRSHIP_SNAPSHOT="$PWD/Preview/Mock-dark.png" "$(swift build --show-bin-path)/Airship"
```

`AIRSHIP_PREVIEW_LIST=1` prints the screen names; use it to choose a screen. `AIRSHIP_WIDTH` / `AIRSHIP_HEIGHT` override the size, `AIRSHIP_APPEARANCE=light|dark|system` the theme.

The window structure is native; controls and chrome use DesignSystem tokens. `--themes all` renders `main` and `terminal` for each curated theme; `--themes midnight,cyber-wave` narrows that list. `AIRSHIP_THEME=<id>` forces a theme for any screen. The manifest also includes `theme-<id>-main` and `theme-<id>-terminal`. Use `settings-appearance`, `controls-states`, `main-hover`, `main-collapsed`, `theme-live` and `palette-themes` to review the theme grid, interaction states, permissions and live Ghostty updates.

Increase Contrast uses the native accessibility Aqua/Dark Aqua appearance, plus SwiftUI increased contrast. It never changes System Settings:

```sh
Preview/render-all.sh --no-build --contrasts normal,high --screens main,terminal,empty,tour-sidebar --sizes small,large /path/to/out
AIRSHIP_PREVIEW_CONTRAST=high AIRSHIP_MOCK=1 AIRSHIP_PREVIEW=1 AIRSHIP_PREVIEW_SCREEN=main AIRSHIP_APPEARANCE=dark AIRSHIP_SNAPSHOT=/tmp/contrast.png .build/debug/Airship
```

High-contrast captures append `-high.png`. Normal captures retain their old names. `AIRSHIP_PREVIEW_RESUME=1` skips existing frames; `AIRSHIP_PREVIEW_BINARY` can pin a baseline binary while working on the next round. Use at most two render jobs on a small host. A theme without an appearance override defaults to Airship Dark; explicit `AIRSHIP_APPEARANCE=light|dark` still renders the configured pair.

Tour screens: `tour-sidebar`, `tour-new`, `tour-palette`, `tour-terminal`, `tour-details`, `tour-appearance`, `tour-invitation`, `tour-live-terminal`. `settings-appearance-sync` covers the opt-in OS pair controls. The first six tour screens use zero units; all are purely in-app. `settings-self-test` shows partial results and a failure hint without executing the CLI test. For keyboard QA, `AIRSHIP_KEYS=cmd+t,return,return,esc` exercises the actual Help shortcut and tour navigation. `AIRSHIP_PREVIEW_TRACE=1` writes a JSON sidecar with effective appearance, tour state and mock CLI calls for each screenshot.

New-thread screens: `session-fresh` (composer with the three chips and recents), `project-finder-recent`, `project-finder-query`, `project-finder-machine`, `project-finder-path` and `project-finder-empty` (the Where finder), `session-popover` (agent and account finder), `model-finder`, `session-failure` (inline failure with safe retry), `session-draft-starting`, `session-lane`, `session-limit` (usage-limit card), `settings-accounts`, `settings-defaults`, and `settings-overrides`. Mock mode reads synthetic launch options, projects and accounts and writes nothing durable. Render with:

```sh
Preview/render-all.sh --no-build --screens session-fresh,project-finder-query,session-popover,model-finder,session-failure,session-limit,settings-accounts --contrasts normal,high /path/to/out
```


Native conversation previews use generated transcript fixtures and never attach a real session:

- `chat-browsing`: pending-message count and Jump to latest while reading history.
- `chat-long`: long mixed conversation with markdown, thinking and tools.
- `chat-diff`: edit tools expanded with colored unified diffs.
- `chat-dialog`: long permission choices, keycaps and the separate Terminal link.
- `chat-dialog-many`: nine choices in the bounded approval scroll region.
- `chat-dialog-terminal`: trust requires the separate Terminal link, with no inline answers.
- `chat-error`: connection failure with hint, copyable command and retry.
- `chat-working`: subtle activity indicator and Stop.
- `chat-empty`: fresh idle session and native multiline composer.
- `chat-terminal`: existing Ghostty view with Terminal selected.

```sh
Preview/render-all.sh --no-build --screens chat-browsing,chat-long,chat-diff,chat-dialog,chat-dialog-many,chat-dialog-terminal,chat-error,chat-working,chat-empty,chat-terminal --contrasts normal,high <output-directory>
Preview/render-all.sh --no-build --screens chat-long --themes all --contrasts normal,high <output-directory>
```

Increase Contrast is selected per preview process; no system settings change. Regenerate all transcript
fixtures with `Fixtures/generate.sh`. The 5,000-event fixture is for bounded-memory regression
coverage; previews display a representative mixed conversation. The native prompt and mode tabs also
appear in `controls-states`.

On a command-line-tools host without XCTest, the focused transcript regression harness can run alone:

```sh
swiftc -swift-version 5 Sources/Airship/Model.swift Sources/Airship/CLI.swift Sources/Airship/Transcript.swift Sources/Airship/ChatHistory.swift Tests/TranscriptHarness.swift -o /tmp/airship-transcript-tests
/tmp/airship-transcript-tests Fixtures/transcript-5000.json
```

It checks bounded preparation, incremental appends, option-like opaque cursors, follower shutdown (including close during the initial read),
idle CPU and final-frame delivery before EOF. The matching XCTest suite also covers null-transcript
fallback, hidden-window reads, same-id replacements and generated follow frames.

Explorer previews: `terminal-explorer` now explicitly selects Terminal. `chat-explorer` shows matching source lists and typed draft attachment chips; `explorer-drop` shows the conversation/composer target outline; `explorer-upload` and `explorer-failure` synthesize inline transfer states without transport. Render these at both sizes and contrasts and across all ten themes. Tahoe should show a native rounded, inset, full-height trailing inspector with its toggle at the upper trailing edge; macOS 15 retains the under-toolbar inspector. Leading sidebar content shifts 8 pt left only on Tahoe, with traffic-light clearance preserved.

For the chrome lane, local checks are build/test only: never launch the preview binary or render script on the owner's Mac. Regression renders run on the designated rendering host under the shared Swift lock, with the repository mirrored including `.git` and excluding `.build*` and root `dist/`.

The checked-in `Shortcuts-chat-dark.png` and `Palette-chat-dark.png` are representative mock captures.

Shortcut discovery previews: `shortcuts` shows the full grouped catalog and status legend; `shortcuts-chat` filters the reference to Conversation; `palette-chat` searches commands for the open synthetic conversation. All key caps come from `Shortcuts.swift`.

```sh
Preview/render-all.sh --no-build --screens shortcuts,shortcuts-chat,palette-chat --contrasts normal,high <output-directory>
Tests/check.sh harnesses
```

The standalone shortcut harness compiles the production catalog/chord matcher with UI counts read from their sources. It audits expanded digit ranges, active scope overlap, system/text reservations, menu equivalents, terminal pass-through, label length and intentional no-key reasons without XCTest or a window. `Tests/check.sh gui` additionally checks mock native menu keys and composer/history/terminal keyboard routing. Trace JSON includes draft, browsing, selected tool, mode and responder state for these checks.

The composer has no newline caption or reserved hint row; the Send tooltip carries Shift Return.
Dialog choices use the shared choice-row component. `controls-states` includes primary/negative
choices and tool disclosure feedback alongside copy/action buttons and session chips. Use
`AIRSHIP_PREVIEW_TRACE=1 AIRSHIP_KEYS=down,return` on `chat-dialog` to inspect the mock
fingerprint-checked answer argv; `AIRSHIP_KEYS=esc` should return to the native prompt.

Machine setup previews: `add-host`, `add-host-codex`, `add-host-manual`, `add-host-copied`,
`add-host-working`, `add-host-error`, `add-host-health`, `host-approval`, `chat-host-approval`.
Render at both sizes and contrasts, then use `--themes all` for all ten themes. Prompt fixtures
are generated from the CLI renderer; mock controls never start an agent or mutate hosts.

Immediate unit actions: `chat-working` shows Stop with ⌃⌘.; `chat-terminal` shows the toolbar Stop; `unit-menu` opens the actual custom unit menu with Stop and Close caps; `stop-toast` exercises the mock Stop path and shows Restart ⌘Z. Render these in both sizes and contrasts. Stop/Close/undo in previews use only the injected mock runner.

`close-toast` exercises mock Close and shows Bring back ⌘Z; `palette-stop` shows Stop caps in search results. `unit-menu` stages the same `ChatUnitMenu.items` content inside the captured window because a separate native popover is outside the window snapshot.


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

Composer command previews contain synthetic skills only: `chat-slash-empty`, `chat-slash-filtered`
(fuzzy name match), `chat-slash-long` (scrolling groups), `chat-slash-terminal` (picker command),
`chat-slash-failure` (hint, copyable command and Retry), `chat-slash-loading`, and
`chat-slash-hint` (completed command with an empty argument placeholder).

```sh
Preview/render-all.sh --no-build --screens chat-slash-empty,chat-slash-filtered,chat-slash-long,chat-slash-terminal,chat-slash-failure,chat-slash-loading --contrasts normal,high <output-directory>
Preview/render-all.sh --no-build --screens chat-slash-long --themes all --contrasts normal,high <output-directory>
```

Tab/Return complete, arrows move the selection and Escape closes. These actions never start runtime
sessions in mock mode. Commands and sources are example strings, independent of installed skills.

Compact dialog review: `chat-dialog` has four Claude permission options; `chat-dialog-many` has
nine choices. Include `chat-block-login`, `chat-block-login-recovered`, `chat-block-trust`,
`chat-block-bypass_confirm` and `chat-block-picker` in `--themes all --appearances dark --sizes
small,large --contrasts normal,high`. Explicit palettes retain their authored light/dark appearance.
Review at least two render/critique/fix rounds, including sidebar and toolbar crops. Use a pinned
`AIRSHIP_PREVIEW_BINARY` for a long matrix while another build runs. Dialog answers use 28 pt rows,
14 pt caps and a single footer. No empty fixed-height wells or nested choice scrolling.

`Tests/check.sh full` compiles production Store, ChatSession and SessionLaunch with a
synthetic entrypoint and injected CLI, without XCTest, services, real runtime sessions or accounts.
One build covers dialog/feed reconciliation, late reads, duplicate New, attachment routing and
optional roster ordering; suspended replies replace timing sleeps. It keeps timing output in its disposable check directory.

Fresh-session screens use the empty transcript fixture. The recovered-login fixture timestamps
the block before synthetic sign-in completion, so it must show Restart session, not Sign in.
Inspect session-failure in a small window: navigation and the inline failure must both remain
visible. `Tests/check.sh gui` covers this viewport regression without starting a runtime.

Chat draft/turn/queue fixtures (synthetic only): `chat-draft-a`, `chat-draft-b` execute a unit
switch with distinct draft text; `chat-interrupt-working`, `chat-interrupt-landed`,
`chat-interrupt-failed` show the composer control and result; `chat-queue-1`, `chat-queue-3`,
`chat-queue-many` show compact pending queues. Render with `--themes all --sizes small,large
--contrasts normal,high`; the light presets remain light when `--appearances dark` is used.
Queue edit/remove/order actions use the same custom controls as production; long queues show a remaining-row scroll cue. `controls-states`
includes Interrupt and queue edit. Draft fixtures use in-memory preferences only.

Attachment previews (synthetic paths and in-memory thumbnails): `chat-attach-empty`,
`chat-attach-file`, `chat-attach-many`, `chat-attach-failed`, `chat-attach-unsupported`,
`chat-attach-queued`, `chat-attach-uploading`, `chat-attach-sent`, `chat-attach-range`.
They cover the paperclip, compact removable chips, image thumbnail, inclusive range, upload
recovery and queue/feed descriptors. No real files or hosts are touched. Render with
`--themes all --appearances dark --sizes small,large --contrasts normal,high`; explicit themes
choose their authored light/dark appearance. Controls-states includes the compact sent chip.

Conversation search uses synthetic `search*.json` fixtures regenerated by `Fixtures/generate.sh`.
Screens: `chat-find-zero`, `chat-find-one`, `chat-find-many`, `chat-find-earlier`, `chat-find-loading`,
`chat-find-error`, `chat-find-context`, `history-search-results`, `history-search-empty`, `history-search-loading`,
`history-search-error`, `history-search-indexing`. Render with `--themes all --contrasts normal,high`
and both small/large sizes. Every hit uses synthetic stable session/event anchors; previews never read
native runtime directories, start runtimes or contact hosts. `controls-states` includes Find match.

Empty detail previews: `all-clear` (Needs You), `empty` (no sessions), `moves-empty`, `history-empty`, and `search-empty` share centered content. Render these in light/dark at both sizes; `states` also covers `EmptyBlock` with stacked actions.
