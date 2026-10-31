# Airship macOS client

Read `../docs/spec/app.md`, `00-architecture.md` and `cli.md`. macOS 15+, SwiftUI, pinned libghostty-spm. The app is a thin client: only `CLI.swift`, `Feed.swift` and `Transcript.swift` spawn local airship commands. Set `AIRSHIP_CLIENT=app` for every CLI invocation. Terminal attachment goes through `airship attach`; the only direct tmux caller is `TmuxHost.runServer`, in launchd helper mode.

Packaged builds (`build.sh`) require Swift 6.2+ and macOS SDK 26+ so modern native chrome is included. The app still runs on macOS 15; raw `swift build` with older tools is only a compatibility check.

`Model.swift` tolerates missing and unknown fields. `Store.swift` applies feed frames, caches on-demand reads, and routes actions. Preserve exact answers and persist answers queued during a move. Every failure shows message, hint and a copyable command. Host headers show the host name; show Auto-review as quiet text and Full Access in amber, and omit the default Asks first mode. The Permissions sheet and palette always show every mode. Amber is reserved for attention and Full Access. Permission changes use CLI dry runs and typed host confirmation.

macOS 26: hide shared toolbar glass around custom 28 pt controls; let the native full-height sidebar and presentation frames own their corners and Increase Contrast outlines, with no opaque toolbar/sidebar fills. Guard Tahoe behavior with `#if compiler(>=6.2)` and `if #available(macOS 26, *)`; preserve macOS 15 chrome and native content safe areas.

Native window structure, custom controls from `DesignSystem/`. Keep `NavigationSplitView`, the `.sidebar` `List(selection:)`, the sidebar filter field, unified toolbar, `SidebarCommands`, native tables, inspector and window behavior. Draw buttons, fields, menu triggers, pill tabs, switches, checkboxes, radio rows, counts, surfaces and popovers through the shared components and theme tokens. No stock bezel button styles, pop-up Pickers, segmented styles, switch appearances or bezelled text fields. `AListChrome` customizes the existing search field and source list without replacing the native search cell, delegates or keyboard routing; defer AppKit style changes outside SwiftUI updates. Use 13 pt sidebar labels, 32 pt rows, 11 pt semibold headers, 11 pt secondary text, neutral rounded selection and trailing disclosures. Search and selection share a 24 pt gutter on macOS 15 and 16 pt native gutter on macOS 26; search is 28 pt tall with 8 pt safe-area clearance. Never use negative sidebar insets. Navigation is text plus a trailing count; New is a toolbar button. Activity uses one 6 pt dot in a fixed 16 pt column. Status shapes live in `Activity.swift`. Nondefault host permission labels stay visible even collapsed; amber means attention or Full Access; failures retain message, hint and a copyable command; no modal alerts.

Themes live in `DesignSystem/Themes.swift`: ten original MIT palettes define complete app chrome and terminal palettes. Apply changes to the existing Ghostty controller; never recreate a terminal to recolor it. `airship-dark` is neutral near-black and the first-launch default; OS sync is opt-in. `ThemeState` persists the theme and OS-sync pair; the existing Appearance shortcuts remain. Add new controls to `controls-states` and render every theme in both window sizes.

The Formation brand mark lives in `Icon/Mark.swift` and `brand/`. Render icons from `app/` with `swiftc -O -o .build/render-icon Icon/Mark.swift Icon/render.swift && .build/render-icon`. Keep terminal licenses and notices. Use synthetic fixtures only; regenerate them with `Fixtures/generate.sh`.

Checks: `Tests/check.sh harnesses` runs isolated standalone regressions; `Tests/check.sh swiftpm` runs the full suite where XCTest is installed. `swift build --build-tests -j 4` reports a missing XCTest module on a command-line-tools-only host. GUI clipboard coverage is opt-in with `AIRSHIP_GUI_TESTS=1 swift test --filter TerminalClipboardTests`; normal tests need no window, real host, tmux server or runtime session.

Preview: `AIRSHIP_MOCK=1 AIRSHIP_PREVIEW=1 AIRSHIP_APPEARANCE=dark AIRSHIP_SNAPSHOT=/tmp/airship.png .build/debug/Airship`. Resolve the binary with `swift build --show-bin-path` when the toolchain uses a different build layout. `AIRSHIP_PREVIEW_SCREEN=<name>` picks a screen (`AIRSHIP_PREVIEW_LIST=1` lists them) and `Preview/render-all.sh <dir>` renders all of them light and dark, small and large; the switches are documented in `../docs/spec/app.md` §18. Window screens render in a real titled window with its toolbar, drawn active using the selected theme. Mock mode must never run an agent session.

Build tests: `AIRSHIP_APP_DEST="$(mktemp -d)" ./build.sh --no-open`. `AIRSHIP_SIGN_ID` defaults to ad-hoc; set it explicitly for stable signing. `AIRSHIP_BUNDLE_ID`, `AIRSHIP_APP_DEST` and `AIRSHIP_APP_NAME` support isolated test bundles. Never replace a real installed app or touch launchd during a test. CLI smoke tests use throwaway `HOME` and `AIRSHIP_HOME`, `init --no-scheduler` and explicit disposable tmux sockets. The app never auto-enables login startup and never installs a helper outside the CLI's recorded install flow.

Guided tour: Help › Take the Tour, ⌘T, palette and empty state use `GuidedTour`, never CLI `tour`. Six anchored steps need no units or runtime. Offer it once after setup; Back/Next/Skip and Esc remain available. A labeled example fills the actual detail region when no terminal is open. General › Run self-test is the only UI route to CLI `tour`; keep partial step results, failure hint and copyable command inline. No tour navigation may attach a terminal or load framework data.

High contrast: `AIRSHIP_PREVIEW_CONTRAST=high` selects native accessibility Aqua/Dark Aqua and increased SwiftUI contrast without changing system settings. `Preview/render-all.sh --contrasts normal,high` renders both; every custom control needs a visible boundary in increased contrast. Verify sidebar top and toolbar crops in every design round. Sheet and toolbar headers have one title, no subtitles; visible Info controls explain consequences only.

New and ⌘N call `beginNew` in `SessionLaunch.swift` to open or retarget a local draft in Chat. Never start on New or draft chip edits. `launchDraft` runs unnamed `start --idle`, then immediately `send --queue` on first Send; service readiness never depends on an app transcript read. Start in Terminal explicitly creates/attaches without sending text. Every kind uses the draft composer; first Send creates a plain session with that kind. Lane also retains inline role/ref and the separate framework Start lane action. Never restore the NewUnitView sheet. `SessionBar` owns chips, lane choices, progress and failures. Host defaults to the last successful host for that kind or local; automatic folder choices and recents exclude live lanes and owned worktrees. Drafts persist locally; mock mode never mutates the CLI or durable preferences. Startup activity and screen text never mark a fresh session submitted. Native send/terminal submit locks placement. Preserve Chat unavailable recovery, read-only programmatic Chat/Take over and the Full Access label. Settings has General, Appearance, Defaults, Hosts, Providers and About; Defaults exposes runtime/model/effort until Overrides & framework opens. New controls belong in the control-state preview.


Native chat is the default unit detail; preserve Chat / Terminal and ⇧⌘J. `Transcript` owns one CLI
follower per visible chat, including ownership of its initial tail read, never runtime file reads. Clear readability handlers at EOF regardless of
generation and in teardown; close stdin and end the process on switch, close, hide/lock and shutdown.
Mock chat only reads generated fixtures. Retain at most 400 prepared events, replace by id and prepare
markdown only on content changes. Use LazyVStack, cursor paging and Jump to latest; no transcript timer.
The composer reuses SessionBar chips and freezes replacement before send. Feed blocked state reads
`dialog` and answers through the existing fingerprint path. Shared dialog/decision options are vertical
`AChoiceRow`s: full width, content-sized single-line labels that wrap only when needed, full-text help, compact number keycaps, primary recommendation/first
choice and destructive negative text. Keep Open Terminal separate as a quiet link. Bound approval/error
scrolling so the composer stays visible; no newline hint caption or empty hint row below it. Dialog keys
live in the catalog and yield to fields/sidebar/terminal/sheets; Escape returns to the composer. Use token colors and contrast-aware borders.
Render `chat-browsing,chat-long,chat-diff,chat-dialog,chat-dialog-many,chat-dialog-terminal,chat-error,chat-working,chat-empty,chat-terminal` at both sizes and contrasts.
The standalone `Tests/TranscriptHarness.swift` verifies bounded preparation and process cleanup without
XCTest; the matching XCTest cases run on the full developer toolchain.

Explorer on Tahoe wraps the NavigationSplitView as a full-height native inspector; its open toggle lives in the inspector toolbar only while it is open (a collapsed inspector keeps its toolbar items in the window), closed toggle at the main toolbar's trailing edge, so exactly one toggle shows. The drop hint is a dismissible one-time `ABanner` tip that retires after dismissal or three launches, never permanent text. macOS 15 retains the detail inspector. Width persistence is native. Use the shared side-panel insets (8 pt top, horizontal 0 on Tahoe / 8 on macOS 15). Explorer matches sidebar rows, trailing disclosures and contrast-aware selection. FileDrops.swift owns batch provider loading and Terminal upload routing; ChatAttachments stages typed Chat draft files and owns inline attachment recovery. ChatPrompt intercepts file URLs before native text drops; ChatView only wires the shared drop zone, prompt callbacks and transfer feedback. Never send or submit a drop automatically. Capture the unit and mode before async work; changed selections retain Chat attachments in the original draft and completed Terminal paths remain copyable for the original unit. Keep synthetic chat-explorer, explorer-drop, explorer-upload and explorer-failure previews current.

Shortcuts: `Shortcuts.swift` is the catalog for action titles, keys, scopes, digit ranges and intentional no-key reasons. Menus, palette caps, `Shortcuts.help` and the searchable shortcuts sheet read it. Conversation keys live in the Conversation section; approval digits are card-scoped and yield to fields. Terminal app navigation is limited by `terminalAppActions`; list and chat action keys otherwise pass through. Explorer keys stay local to its focused List. New frequent actions need a catalog entry and discovery through a menu, tooltip or palette. Run `app/Tests/check.sh harnesses` from the repository root for the standalone catalog contract on hosts without XCTest, plus `app/Tests/check.sh gui` for mock menu/keyboard checks. Render `shortcuts`, `shortcuts-chat` and `palette-chat` in both sizes and contrasts.

Machine setup: AddHostSheet defaults to an agent conversation. HostSetup reads the CLI-owned
`host setup-prompt`, starts an unnamed local orchestrator only outside mock mode and opens Chat.
Machine proposals use the shared DecisionCard in Needs You and Chat; approval calls operator-only
`host approve --operator`. Keep checks, failures and copyable recovery visible. HostHealthSheet
and manual-add success show every check with Recheck. Preview states are `add-host`,
`add-host-codex/manual/copied/working/error/health`, `host-approval`, `chat-host-approval`.

Stop and Close to History are immediate and share `UnitActions` across composer, toolbar, unit/context menus, palette and keyboard. Show catalog caps on every control. Stop keeps the unit and offers Restart; Close uses the returned archive ID for Bring back (`history resume`). Toast undo lasts 30 seconds while that toast is visible; Stop/Close undo takes priority over composer and Terminal ⌘Z during that window. Forget and Accept All keep their confirmation. Preview `chat-working`, `chat-terminal`, `unit-menu` and `stop-toast` in both sizes and contrasts.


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

Composer commands: `ComposerCommands.swift` owns CLI `unit-commands` reads; never scan skills in
Swift. `DesignSystem/SlashPopup.swift` draws the bounded list; ChatView only anchors it and routes cataloged
Conversation keys, while ChatPrompt keeps native editing/IME. Invalidate on unit/runtime/cwd change.
Complete `/name `; ChatSession sends the native invocation through the ready gate. Interactive entries
switch to Terminal on Send; retain failed drafts and recovery there. Render synthetic `chat-slash-*`,
including empty/loading/failure, in all themes and both contrasts.

Dialogs share content-sized, untruncated answer rows, minimal padding and compact keycaps with decisions and
recovery, with one quiet footer, keeping Chat visible; only the outer approval region scrolls above the pinned composer. Successful choices clear
Chat and Needs You immediately. Full feed frames reconcile blocked state and invalidate pending dialog reads; a read
keeps a matching visible card. Consume a stale-frame fence once, request fresh status and
allow later blocks; never retain an indefinite answered-fingerprint tombstone. `app/Tests/check.sh full` runs production dialog,
launch and attachment regressions with disposable homes and inherited containment; keep its injected-CLI paths isolated.

New: guard queued launches synchronously and close the old transcript follower synchronously before
awaiting launch; the returned unit seeds the sidebar immediately. Draft resolution reads config before first Send; optional models/defaults load separately and never gate input. Existing-chat transcript loading is independent of roster loading.
SessionLaunch records New/config/roster/start/Chat/first-idle timestamps for synthetic audits.
The pending SessionWorkspace uses a finite GeometryReader viewport and vertical ScrollView; long launch failures
wrap within the proposed detail width, never enlarge the native split view's ideal height.

ConversationDrafts persists local host/unit drafts (text, attachments), slash selection/dismissal and failed sends across session
changes. Select drafts synchronously before Send; async completion clears only the original unchanged draft.
Mock stores never access durable drafts. ChatQueue reads feed `unit.queue` and mutates it through
revision-checked CLI commands: 28 pt single-line rows, at most four above the composer. Delivered rows
come only from native transcript events; retain acknowledged queue IDs in local preferences across
paging, eviction and relaunch. Interrupt calls only CLI `interrupt`: composer button, Conversation
⌃⇧⌘., short success notice/inline recovery. Escape/slash keys stay local; Stop remains separate.
Render `chat-draft-a/b`, `chat-interrupt-working/landed/failed`, `chat-queue-1/3/many` in every theme,
size and contrast.

ChatAttachments owns typed draft files/images and CLI args; DesignSystem/AttachmentChips.swift owns
visuals. Chat drops stage chips; Terminal retains FileDrops uploads. Paste handles file URLs and
PNG/TIFF before text. Only Send uploads (`send --attach` / `--attach-range`), capturing the original
target/files and preserving drafts/failures. Keep chip name/size/thumbnail, line ranges, keyboard
removal and VoiceOver labels. Queue counts use CLI metadata; sent chips use native descriptors without
optimistic duplicates. Never open host descriptor paths locally or delete user sources on removal.
Pasted PNGs persist in the app support directory for queued references. Mock mode uses synthetic
in-memory images/paths: no panels, selected-file reads or pasted-image writes. Render
`chat-attach-empty/file/many/failed/unsupported/queued/uploading/sent/range` in every theme, size and contrast.

ConversationSearch.swift owns loaded-feed find and CLI-backed retained-history search. ⌘F is contextual Chat find /
sidebar filter and stays with Terminal there; ⌘G/⇧⌘G require find navigation and yield to composer
editing. ⇧⌘F searches conversations. Keep stable host/unit/session/event anchors, generation checks that discard stale completions,
400-event/300-result bounds, index continuation and coverage warnings. Historical Chat is read-only:
indexed `transcript --session --around/--before/--full`, no follower/composer/session creation.
Render `chat-find-zero/one/many/earlier/loading/error/context` and
`history-search-results/empty/loading/error/indexing` in every theme, both sizes and contrasts;
include match styling in controls-states.
