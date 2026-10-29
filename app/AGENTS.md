# Airship macOS client

Read `../docs/spec/app.md`, `00-architecture.md` and `cli.md`. macOS 15+, SwiftUI, pinned libghostty-spm. The app is a thin client: only `CLI.swift`, `Feed.swift` and `Transcript.swift` spawn local airship commands. Set `AIRSHIP_CLIENT=app` for every CLI invocation. Terminal attachment goes through `airship attach`; the only direct tmux caller is `TmuxHost.runServer`, in launchd helper mode.

`Model.swift` tolerates missing and unknown fields. `Store.swift` applies feed frames, caches on-demand reads, and routes actions. Preserve exact answers and persist answers queued during a move. Every failure shows message, hint and a copyable command. Host headers show the host name; show Auto-review as quiet text and Unattended in amber, and omit the default Asks first mode. The Permissions sheet and palette always show every mode. Amber is reserved for attention and unattended. Permission changes use CLI dry runs and typed host confirmation.

macOS 26: hide shared toolbar glass around custom 28 pt controls; let the native full-height sidebar and presentation frames own their corners and Increase Contrast outlines, with no opaque toolbar/sidebar fills. Guard Tahoe behavior with `#if compiler(>=6.2)` and `if #available(macOS 26, *)`; preserve macOS 15 chrome and native content safe areas.

Native window structure, custom controls from `DesignSystem/`. Keep `NavigationSplitView`, the `.sidebar` `List(selection:)`, the sidebar filter field, unified toolbar, `SidebarCommands`, native tables, inspector and window behavior. Draw buttons, fields, menu triggers, pill tabs, switches, checkboxes, radio rows, counts, surfaces and popovers through the shared components and theme tokens. No stock bezel button styles, pop-up Pickers, segmented styles, switch appearances or bezelled text fields. `AListChrome` customizes the existing search field and source list without replacing the native search cell, delegates or keyboard routing; defer AppKit style changes outside SwiftUI updates. Use 13 pt sidebar labels, 32 pt rows, 11 pt semibold headers, 11 pt secondary text, neutral rounded selection and trailing disclosures. Search and selection share a 24 pt gutter on macOS 15 and 16 pt native gutter on macOS 26; search is 28 pt tall with 8 pt safe-area clearance. Never use negative sidebar insets. Navigation is text plus a trailing count; New is a toolbar button. Activity uses one 6 pt dot in a fixed 16 pt column. Status shapes live in `Activity.swift`. Nondefault host permission labels stay visible even collapsed; amber means attention or unattended; failures retain message, hint and a copyable command; no modal alerts.

Themes live in `DesignSystem/Themes.swift`: ten original MIT palettes define complete app chrome and terminal palettes. Apply changes to the existing Ghostty controller; never recreate a terminal to recolor it. `airship-dark` is neutral near-black and the first-launch default; OS sync is opt-in. `ThemeState` persists the theme and OS-sync pair; the existing Appearance shortcuts remain. Add new controls to `controls-states` and render every theme in both window sizes.

The Apex brand mark lives in `Icon/Mark.swift` and `brand/`. Render icons from `app/` with `swiftc -O -o .build/render-icon Icon/Mark.swift Icon/render.swift && .build/render-icon`. Keep terminal licenses and notices. Use synthetic fixtures only; regenerate them with `python3 Fixtures/generate.py`.

Checks: `nice -n 10 swift build -j 4`, `swift test` where XCTest is installed. `swift build --build-tests -j 4` reports a missing XCTest module on a command-line-tools-only host. GUI clipboard coverage is opt-in with `AIRSHIP_GUI_TESTS=1 swift test --filter TerminalClipboardTests`; normal tests need no window, real host, tmux server or runtime session.

Preview: `AIRSHIP_MOCK=1 AIRSHIP_PREVIEW=1 AIRSHIP_APPEARANCE=dark AIRSHIP_SNAPSHOT=/tmp/airship.png .build/debug/Airship`. Resolve the binary with `swift build --show-bin-path` when the toolchain uses a different build layout. `AIRSHIP_PREVIEW_SCREEN=<name>` picks a screen (`AIRSHIP_PREVIEW_LIST=1` lists them) and `Preview/render-all.sh <dir>` renders all of them light and dark, small and large; the switches are documented in `../docs/spec/app.md` §18. Window screens render in a real titled window with its toolbar, drawn active using the selected theme. Mock mode must never run an agent session.

Build tests: `AIRSHIP_APP_DEST="$(mktemp -d)" ./build.sh --no-open`. `AIRSHIP_SIGN_ID` defaults to ad-hoc; set it explicitly for stable signing. `AIRSHIP_BUNDLE_ID`, `AIRSHIP_APP_DEST` and `AIRSHIP_APP_NAME` support isolated test bundles. Never replace a real installed app or touch launchd during a test. CLI smoke tests use throwaway `HOME` and `AIRSHIP_HOME`, `init --no-scheduler` and explicit disposable tmux sockets. The app never auto-enables login startup and never installs a helper outside the CLI's recorded install flow.

Guided tour: Help › Take the Tour, ⌘T, palette and empty state use `GuidedTour`, never CLI `tour`. Six anchored steps need no units or runtime. Offer it once after setup; Back/Next/Skip and Esc remain available. A labeled example fills the actual detail region when no terminal is open. General › Run self-test is the only UI route to CLI `tour`; keep partial step results, failure hint and copyable command inline. No tour navigation may attach a terminal or load framework data.

High contrast: `AIRSHIP_PREVIEW_CONTRAST=high` selects native accessibility Aqua/Dark Aqua and increased SwiftUI contrast without changing system settings. `Preview/render-all.sh --contrasts normal,high` renders both; every custom control needs a visible boundary in increased contrast. Verify sidebar top and toolbar crops in every design round. Sheet and toolbar headers have one title, no subtitles; visible Info controls explain consequences only.

New and ⌘N call `beginNew` in `SessionLaunch.swift`: unnamed `start --idle`, then the returned unit in Chat. Terminal mode attaches on demand. Never bring back the NewUnitView sheet. `SessionBar` owns quiet chips and inline lane choices, progress and failures. Observe terminal submissions synchronously before replacement can stop a unit; existing/relaunched sessions are immutable except model/effort/context via `set`. Mock mode must return before every start, stop or replacement. Persist app launch choices per host, but let the CLI resolve names, framework policy and models. Settings has General, Appearance, Defaults, Hosts and About; Defaults exposes only runtime/model/effort until Overrides & framework opens. New controls belong in the control-state preview.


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

Shortcuts: `Shortcuts.swift` is the catalog for action titles, keys, scopes, digit ranges and intentional no-key reasons. Menus, palette caps, `Shortcuts.help` and the searchable shortcuts sheet read it. Conversation keys live in the Conversation section; approval digits are card-scoped and yield to fields. Terminal app navigation is limited by `terminalAppActions`; list and chat action keys otherwise pass through. Explorer keys stay local to its focused List. New frequent actions need a catalog entry and discovery through a menu, tooltip or palette. Run `python3.12 app/Tests/test_shortcuts.py` from the repository root for the standalone catalog contract on hosts without XCTest, plus `python3.12 app/Tests/test_menu.py` for mock menu/keyboard checks. Render `shortcuts`, `shortcuts-chat` and `palette-chat` in both sizes and contrasts.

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

Composer commands live in ComposerCommands.swift and DesignSystem/SlashPopup.swift. ChatView only
anchors the surface and wires keys; ChatPrompt retains native editing/IME. Read `unit-commands`
through CLI; never scan skills in Swift. Invalidate on unit/runtime/cwd changes and bound long lists.
Complete `/name `, then send the native invocation through ChatSession and the existing ready gate.
Interactive entries switch to Terminal on Send; keep errors and failed drafts recoverable there.
Local popup keys live in the shortcut catalog and Conversation reference. Preview `chat-slash-*`
uses synthetic rows only, including empty/loading/failure. Render all themes and both contrasts.

Dialog compactness is a shared control rule, including decisions and recovery: content determines
height; labels stay on one line when they fit and wrap without truncating the answer. Small
keycaps, minimal padding and one quiet footer keep Chat visible. The outer approval region is
the only scrolling container above the pinned composer. Successful choices clear Chat and Needs
You immediately; full feed frames reconcile blocked state and invalidate pending dialog reads.
Reads retain a matching visible card instead of flashing it away.

Configured/remembered New launches do not wait for model-menu reads. Runtime fallback uses cached
rosters or concurrent models/defaults reads; existing-chat transcript loading is independent of
roster loading. The returned unit seeds the sidebar immediately and queued New is guarded
synchronously. SessionLaunch retains timestamps for New, config, roster, start, Chat and first
idle observation for synthetic timing audits.

Dialog regressions without XCTest: `python3.12 Tests/test_dialogs.py` builds the production app
with a synthetic entrypoint under the shared Swift lock. Keep its injected-CLI paths isolated.
Do not retain an indefinite answered-fingerprint tombstone: consume a stale-frame fence once,
request fresh status and allow later blocks to surface.

The pending SessionWorkspace owns a finite GeometryReader viewport and vertical ScrollView.
Long inline launch errors must wrap inside the proposed detail width instead of expanding the
native split view's ideal height. New closes the old transcript follower synchronously.

ConversationDrafts owns local host/unit draft persistence across session changes, including slash
selection/dismissal and failed sends. Select drafts synchronously before Send; async results must
only clear the original target’s unchanged draft. Mock stores never read/write durable drafts.
ChatQueue reads unit.queue through the feed and uses CLI revision-checked queue mutations; keep
28 pt single-line rows and a four-row viewport above the composer. Native transcript events own
delivered feed rows; never insert an optimistic duplicate. Interrupt uses CLI interrupt only,
with ⌃⇧⌘. in the Conversation catalog, a composer button and a short success notice/inline
recovery. Keep Escape and slash keys local. Preview chat-draft-a/b, chat-interrupt-working/landed/failed,
chat-queue-1/3/many in all themes, sizes and contrasts. Stop remains a distinct lifecycle action.

Delivered queue ids acknowledged in the native transcript are retained in the conversation’s local
preferences, so paging, bounded history eviction and relaunch do not resurface delivered queue rows.

ChatAttachments owns typed local draft files/images and CLI attachment args; shared visuals live
in DesignSystem/AttachmentChips.swift. Chat drops stage chips; Terminal retains FileDrops upload
routing. Paste intercepts file URLs and PNG/TIFF before ordinary text. Send alone uploads through
CLI `send --attach` / `--attach-range`, captures the original target/files, and preserves failures
and drafts. Chips retain name/size/thumbnail, line ranges, keyboard removal and VoiceOver labels.
Never open a descriptor's host path locally. Queue counts read CLI metadata; sent chips come from
native transcript descriptors, with no optimistic duplicate. Mock mode uses synthetic in-memory
images/paths only and never opens panels, reads selected files or saves pasted images. Render
chat-attach-empty/file/many/failed/unsupported/queued/uploading/sent/range in every theme, size and
contrast. Pasted PNGs persist under the app's support directory because queued local references
can still need them; never delete user source files on chip removal.

ConversationSearch.swift owns local loaded-feed find and CLI-backed retained-history search. ⌘F is
contextual Chat find/sidebar filter and stays with Terminal there; ⌘G/⇧⌘G advance only while find owns
navigation, yielding to composer editing. ⇧⌘F opens cross-conversation search. Preserve stable host,
unit, session and event anchors. Historical Chat is read-only, has no follower/composer/session creation,
and uses indexed `transcript --session --around/--before/--full` reads. Surface index continuation and
coverage warnings. Search generations discard stale completions. Keep the 400-event/300-result bounds.
Render `chat-find-zero,chat-find-one,chat-find-many,chat-find-earlier,chat-find-loading,chat-find-error,chat-find-context,
history-search-results,history-search-empty,history-search-loading,history-search-error,
history-search-indexing` in every theme, both sizes and contrasts. Add match styling to controls-states.
