# macOS UX audit — round 2

Baseline captures: `.renders/beta-round-1/`. All 81 baseline screens were captured in both appearances, both sizes and native high-contrast appearances: 648 frames. A pinned audit binary preserved the baseline while source changes were developed. Values below are points from the 820 × 540 small capture and source layout constants; raster coordinates are 1× on this preview display. The previous audit follows for historical context.

| Screen | Element / concrete problem | Measured baseline | Target |
|---|---|---|---|
| Main, every window | Default greys carry a visible violet bias | Canvas 0x101115, sidebar 0x16171C; channel spread 5–6 | Achromatic 0x111111 canvas, 0x181818 sidebar; 1 px divider |
| First launch | Appearance follows OS automatically | theme defaults to `sync` | `airship-dark`; OS sync opt-in; retain saved choices |
| Main sidebar | Search and selection have different leading edges | Search x17–252 (235 w); selected pill x33–236 (203 w) | Shared x24 native gutter and 212 pt visual width at the 260 pt sidebar |
| Main sidebar | Search has no resting boundary | 28 h, 13 regular, 0 border | 28 h, 13 regular, native text/clear-button insets; one visual hairline; contrast border |
| Main sidebar / contrast | Toolbar safe area has no explicit breathing room | Search y52; 8 pt native gap only; full-size content window | 8 pt safe-area clearance below the 52 pt toolbar; outline contained below toolbar |
| Main sidebar | New occupies a navigation row | 32 h; pencil + label + shortcut | Compact 28 h toolbar button, text only |
| Main sidebar | Navigation consumes a symbol column | 16 pt tray/arrows/clock, text x65 | Text-only pages with counts at one trailing edge |
| Main sidebar | Unit text shifts when parent has children | Root text x65; nested x78; leading disclosure x14 | Fixed 16 pt child indent; trailing chevrons; fixed status column |
| Main sidebar | Status shape changes by state | 7 pt dots, 14–16 pt arcs/rings/dashes | One 6 pt dot, 16 pt slot; subtle working pulse |
| Main sidebar | Counts compete with selection | 18 h filled capsules, min 20 w; ages have no fixed width | 28 pt right-aligned column, 11 pt SF Mono; amber attention |
| Main sidebar | Host labels mix glyphs and modes | 11 medium host + 11 regular mode, even Asks first | 11 semibold host; only Auto-review/Full Access as 11 pt text |
| Main sidebar | Shell group is jargon and a decorative icon | Other Panes + dashed 16 pt rectangle | Shells, count and trailing disclosure only |
| Main sidebar | Too many type styles | 13 regular rows; 11 medium host/count; subheadline key | 13 regular rows, 11 semibold headers, 11 regular secondary |
| Main toolbar | Redundant second line | Title y20, “3 items” y34; terminal host/state subtitle | Single 13 pt semibold title, vertically centered |
| Main toolbar | New is an unexplained plus with a second trigger | 28 pt plus and 20 pt chevron | Labeled New, one primary hit target; type choice in sheet |
| Needs You | Recommendation adds an extra paragraph | “Recommended:” line + Accept button | Recommendation is primary action; full answer in tooltip if long |
| Needs You | Cards repeat non-question labels | Permission glyph/title + meta + dialog paragraph | Question first, one 11 pt meta line, actions |
| Needs You | Wide cards read like forms | 1080 max width; permanent free-answer field | 760 max readable width; custom answer behind “Reply…” |
| Empty | Oversized stock symbols, title and explanation | Native unavailable view; 3 lines and stub-runtime jargon | One short 13 pt line and clear actions; no illustration |
| Sheets | Header repeats context as subtitle | 15 pt title + 11 pt subtitle + hairline | One title; essential destination/name in title or labeled body |
| Forms / Settings | Info rings repeat labels | Info after most labels | Help tooltips; visible Info only for real risk/side effects |
| Palette | Generic info mark on every utility command | 16 pt ring per row | No decorative info glyph; consistent row title edge |
| Settings | Navigation is mouse-only | Rail onTapGesture; no actual Button | Native keyboard-focusable buttons with shared focus ring |
| Tour | Walkthrough has no app UI | Calls CLI `tour`, requires 2 free slots | Six anchored in-app steps; zero CLI calls, zero runtime requirement |
| General | No visible self-test results | Tour emits hidden CLI smoke test | Run self-test, inline step results, hint and copyable command |
| Custom controls / contrast | Boundaries ignore increased contrast | Low-contrast token hairlines / no outline for quiet controls | Explicit increased-contrast boundaries and preserved focus ring |

Icon-by-icon inventory: [icon-inventory.md](icon-inventory.md). The critique log below records the refinement rounds; final measurements are recorded after the last capture.


## Render critique log

Every round includes light/dark, small/large and Increase Contrast, contact sheets, and full-size sidebar-top/toolbar crops. Baseline references are pinned to the original executable. All data is synthetic.

| Round / directory | Captures | Critique and resulting fix |
|---|---:|---|
| `beta-round-1` | 648 | All 81 baseline screens. Violet-grey chrome, mismatched leading edges, ring/arc status family, decorative navigation, repeated toolbar/sheet text and invisible CLI “tour”. Rebuilt the shell/theme and added the in-app tour and separate self-test. |
| `beta-round-2` | 96 | Reduced text reveals alignment errors more clearly. Search and pills still differ by 16 pt; Reply occupies an unnecessary line. Palette coach obscures search. Inlined Reply, narrowed card measure, shortened the tour palette and placed its coach below. |
| `beta-round-3` | 64 | High-contrast boundaries are visible, but native list margins still disagree. Terminal spotlight is too broad; Appearance spotlight covers the entire grid. Tightened spotlights to terminal output and the theme/OS-sync row. |
| `beta-round-4` | 72 | Full-width AppKit style exposes doubled native disclosures and clips the search border. Rejected that style; flattened host containers into native list rows, with trailing disclosures and explicit keyboard routing. |
| `beta-round-5` | 56 | Process-local accessibility flag now reproduces native outlines. Titlebar clearance is correct; first row needs an explicit 8 pt gap. Remaining 8 pt search/row mismatch comes from native alignment outsets. |
| `beta-round-6` | 8 | Rejected plain table styling: it changes native row spacing and still fails to align the field. Kept the source-list structure and removed its unused leading outline column. |
| `beta-round-7` | 8 | Geometry trace identifies search header cell x24 / 212 w versus editor frame x16 / 228 w. Removed extra row padding; preserved fixed 32 pt rows and the count column. |
| `beta-round-8` | 8 | Direct frame clamping is reset by native alignment layout. Rejected frame mutation. The explicit first-row gap works; chrome and search cell content must use the positive alignment rect instead. |
| `beta-round-9` | 8 | Drawing inside the row slot aligns the border. The cell experiment regresses ⌘F, so the native search cell is restored and the decorative magnifier removed without changing its routing. |
| `beta-round-10` | 728 | Full 91-screen matrix, including all six tour stops, the invitation, live terminal, optional OS sync, self-test results, all ten themes and control states. 11 menu/keyboard tests pass. Found a partial tour-palette row and copy left over in the component gallery. |
| `beta-round-11` | 48 | Final main, terminal, adoption, gallery, empty-state samples and tour-palette pass in all eight combinations. Whole palette rows and measured coach height fit the minimum window; keyboard focus leaves the retained terminal during the guide. Answer keys now use the visible alternatives and filtered dialog card. Back from Appearance returns to the main window even when the tour began in Settings; dismissal restores the original Settings pane. All 13 menu/keyboard tests pass. |

The accessibility appearance names alias ordinary Aqua/Dark Aqua on this SDK unless the accessibility trait is supplied. After discovering this, the pinned original executable also receives the process-local trait in `.renders/beta-baseline-contrast/`; all 81 original screens in both sizes and appearances (324 frames) provide the true outlined-control before images. The harness requests the named appearance, supplies a process-local `NSWorkspace.accessibilityDisplayShouldIncreaseContrast` getter and the SwiftUI contrast trait. It changes no machine preferences. JSON traces record the flag and geometry; native outlined SidebarCommands controls prove the trait is active.


## Final measurements and verification

| Surface / element | Final value / evidence |
|---|---|
| Sidebar width / canvas separator | 260 pt; one native hairline |
| Shared search / selection / header leading edge | x24; visual field and pill width 212 pt |
| Search | y60, height 28; 13 pt regular; native text starts x44 (20 pt inset), native clear target retained |
| Safe area / first row | Toolbar bottom y52; 8 pt gap to field; 8 pt gap to first pill at y96 |
| Page and unit rows | 32 pt; first native cell is 40 pt including the explicit 8 pt gap |
| Host header | 28 pt minimum, 12 pt group separation; 11 pt semibold |
| Unit text / nesting | Root x56, child x72; fixed 16 pt step; 6 pt dot in 16 pt slot |
| Count / age column | 28 pt, right edge x228; 11 pt SF Mono; attention amber, ordinary counts tertiary |
| Toolbar | One 13 pt semibold title; 14 pt regular functional glyphs; 28 pt action hit targets |
| Needs You | 20 pt canvas inset; 760 pt maximum card width; 13 pt semibold question, 11 pt metadata |
| Card density | First baseline card 208 pt → 140 pt; second 174 pt → 106 pt; all three primary action rows fit the small window |
| Resting field boundary | Hairline in normal contrast, 1 pt under Increase Contrast; one boundary, no clipped top edge |
| Minimum window | 700 × 440; eight additional main/tour-palette captures; no cut-off controls or coach actions |
| Default palette | Neutral canvas/sidebar; three text levels; restrained steel accent; all ten theme audits pass |
| Tour | Six stops; zero-unit and existing-terminal paths; Back, Next, Done, Skip, Esc, ⌘T and palette entry verified |

Round 10 contains the complete 91-screen × two appearances × two sizes × two contrasts matrix (728 frames). Round 11 repeats the six affected surfaces after final corrections (48 frames). Contact sheets and full-size sidebar/toolbar crops are beside the captures. The minimum-window set and eight captured keyboard walkthroughs supplement the eleven critique rounds. The before/after selection is in `LANE-REPORT.md` at the repository root.

Validation: debug and isolated ad-hoc app-bundle builds pass; 13 executable mock menu/keyboard tests pass; the ten-theme audit has zero failures; boundary checks pass (9 tests); all Swift test sources parse; working-tree scrub and whitespace checks pass. XCTest is unavailable on this machine, so the Swift suite must run on another machine. The real CLI self-test was deliberately not run: validation uses mock results and never starts runtimes or services. Full-history scrub still reports 14 identity findings from seven pre-existing commits; this lane does not rewrite history. Protected notification and Python files, and Store/Model/CLI/Feed, are unchanged.

---

# macOS UX audit

Baseline: `swift build -j 4` passed. All 55 preview screens rendered in light/dark at small/large (220 PNGs in `.renders/round-1`). Reviewed contact sheets and full-size shell, form and Settings renders. The comparison standard is the quiet hierarchy, soft controls and deliberate rhythm of contemporary conversational desktop apps.

| Surface | Concrete finding | Decision / fix |
|---|---|---|
| Sidebar rhythm | Dense ~28 pt rows; host gaps feel unrelated to row rhythm. Page icons, parent marks and leaf marks occupy different columns. | 32 pt rows, 13 pt labels, 16 pt icon columns, one 16 pt nesting step, 12 pt separation between host groups. |
| Sidebar hierarchy | Parent disclosure consumes space only on some rows; nested children visually compete with independent units. Other Panes counts use a separate badge treatment. | Reserve disclosure space, align sibling names, share a quiet count capsule. Preserve real parent/child semantics and disclosure keyboard behavior. |
| Selection and hover | System selection depends on activation/accent; the main card's blue outline is much louder than its question. Hover targets have inconsistent radii. | Neutral rounded row selection, quiet hover, 7 pt controls; selected cards use a subtle token border. Explicit keyboard focus remains accented. |
| Host headers | Permission labels are visible, but weak type and tight grouping flatten the host hierarchy. Collapsed state lacks an intentional visual rhythm. | Quiet 11 pt host headings, full permission label even collapsed, predictable header spacing, retain context menus and drop targets. |
| Create and filter | New exists only as a small toolbar plus; the filter is a grey AppKit search bezel. | Add a top-of-sidebar New row with shortcut hint. Keep `.searchable` and its focus/routing; apply a soft fill and custom focus border from DesignSystem. |
| Toolbar | Native button/toggle/menu presentations feel unrelated to sheet controls. The small inspector window can overflow actions. | Custom 28 pt icon hit targets, neutral active state, consistent hover/pressed/focus/disabled states. Keep unified toolbar and native overflow. |
| Inbox | Tiny bezel buttons and short answer fields undermine hierarchy; 3/10 pt internal gaps are inconsistent. | 28 pt custom actions and fields, 4/8/12/16 pt rhythm, filled Accept on current card, readable subdued metadata. |
| Moves / History | Edge-to-edge zebra striping, small action bezels and clipped state text at small size. | 20 pt page inset, themed table surface, 36 pt rows and custom compact actions; wrap routes at compact widths, retain state tooltips/details and prioritize state width. |
| Sheets | Shared components exist, but 5 pt radii, strong outlines and white field fills imitate stock bezels. Add-host's small viewport hides the final radio row without a strong scroll cue. | Soft inset fields and selectors, 7 pt control radii, pill tabs, consistent 20 pt sheet padding and pinned footer; retain body scrolling/fade. |
| Settings | Right-aligned 180 pt labels scatter short forms. Appearance has only a three-way mode control. | Leading-aligned labels, consistent control column. Live theme preview grid, OS sync with independently chosen light/dark palettes; retain icon/font/motion settings. |
| Palette | Input is already plain, but selected row has a sharp accent stripe and search focus feels separate from fields. | Neutral rounded selection, soft input/focus treatment, shared section labels and key caps; add searchable theme commands. |
| Toasts / banners | Error command is compressed to one line at small width; actions have different heights from shell controls. | Wrap copyable commands, share button states/radii, retain message + hint + copy action and pinned placement. |
| Setup / empty / terminal | Setup and empty actions still have native bezels; terminal background only follows light/dark. | Shared button styles on all paths; terminal gets the chosen theme's full palette without reconnecting. |
| Control states | Icon buttons lack pressed/disabled styling; custom menus use pointer-only rows; radio/checkbox rows need explicit accessible actions. | One control system, native Menu keyboard navigation behind custom selector triggers, accessible buttons/toggles and deterministic hover/press/focus previews. |
| Themes | Fixed app palette and a derived terminal ANSI set cannot express a curated theme. | Ten original MIT palettes defining complete chrome and terminal tokens; amber stays attention/Full Access in chrome. Cyber Wave alone adds a subtle cool gradient. |

Decisions: retain `NavigationSplitView`, `.sidebar` `List(selection:)`, `.searchable`, unified toolbar, tables, inspector and native window behavior. Custom controls live in `DesignSystem/`. Keep existing actions, shortcuts, exact answers, confirmation flows and thin-client boundaries. Never recreate a live terminal to apply a theme. Validate four or more render/critique/fix rounds, both appearances, window sizes, every theme and forced interaction states. Do not change Store, Model, CLI or Feed logic.

Review outcome: five render → critique → fix rounds completed. Round 1 established the 220-image baseline. Round 2 corrected custom menu triggers, toolbar hit targets and compact tables. Round 3 covered all ten themes, forced control states and live terminal recolouring; it exposed and fixed preview preference leakage. Round 4 rendered and visually reviewed all 80 screens in both appearances and sizes (320 images), catching Explorer selection, count alignment and compact sheet issues. Round 5 verified those fixes in 64 focused captures, plus four long-host-label captures. Permission choices fit the compact Add Machine sheet, host modes retain priority, tables wrap routes, and component pages size to their content. Native overflow and intentional one-line name/path truncation remain; no clipped controls were found in the final review.

## Native conversation audit

The unit detail now uses an open, centered conversation with a docked native prompt. The review target
is the density and reading flow of contemporary agent desktop conversations, using Airship’s own
surfaces and controls. All inputs are generated synthetic fixtures; no runtime or service was started.

| Render round | Frames | Critique and correction |
|---|---:|---|
| `.renders/round-1` | 48 | Prose and inline dialog hierarchy worked. Initial geometry falsely showed Jump to latest, history entered the titlebar, Terminal truncated, and tools had excessive gaps. Added user-scroll detection, clipping, a wider mode selector and 6 pt tool gaps. |
| `.renders/round-2` | 48 | Safe area and selector corrected. Expanding tools on appearance destabilized lazy-stack tail estimation and could leave a blank viewport. Initialize expansion before layout and use native edge anchoring. |
| `.renders/round-3` | 48 | Stable tail and final paragraph above the composer. Diff highlights stopped at intrinsic text width and file headers were colored. Extend row fills across output and keep headers neutral; anchor the edit preview. |
| `.renders/round-4` | 48 | Small and large diffs readable; working preview includes running tool and draft. New overflowed at 820 pt. Consolidate chat’s secondary actions into one menu; preserve terminal toolbar and Details shortcut. |
| `.renders/round-5` | 48 | Chat/Terminal, actions, New and Search fit the small toolbar. Empty, working, diff, dialog and Terminal states remain readable in both appearances, sizes and contrasts. No blank history or clipped composer controls. |

Each round covers six screens at 820×540 and 1440×1000, light/dark, normal/Increase Contrast.
Full-size captures include the sidebar top and toolbar. `.renders/critique.md` retains the working
review notes; `.renders/themes` holds the ten-theme conversation matrix. No machine accessibility
settings are changed. New prompt/mode controls are also in the control-state preview.

The retained event window is 400; a new append prepares one event and unchanged frames prepare none.
The standalone debug harness decoded the 5,000-event fixture in about 105 ms, prepared the retained
400 in 14 ms, and applied 100 appends in 24 ms. Peak resident memory for the full harness was about 34 MB, including a separate 1.6 MB
initial-page ownership test; this is not an app-window memory measurement. Closing the follower ended its process, with 0.0004 s
CPU over a subsequent 0.5 s idle sample. Eight immediate-exit followers retained their final reset
before EOF. The initial read and follower did not overlap, and closing during an initial read ended
that process too. XCTest is unavailable on the command-line-tools host; the full suite runs elsewhere.

The ten-theme conversation matrix completed 80 captures. The control-state matrix covers all ten
themes at both size classes and contrasts; disabled native prompts use disabled text and reject edits.


## Explorer and side-panel chrome audit

Headless local compilation and XCTest are paired with synthetic macOS 15 renders on the rendering host. The owner’s Mac never launches a window for this lane. Tahoe uses the native full-height inspector outside the navigation structure, preserving the native frame, safe areas and contrast outline. Its leading sidebar removes only the extra 8 pt horizontal padding; macOS 15 keeps the previous inset. Rows remain 32 pt, labels 13 pt, metadata/headers 11 pt and nesting 16 pt.

| Review | Finding / correction |
|---|---|
| Initial compact/large shell and drop review | A 200 pt Explorer could compress a nested selected folder name to an ellipsis. Prefer the filename; show unit metadata only when it fits and retain full context in help. |
| Compact failure review | Rendering a full copyable command in both footer and composer increased the minimum content height beyond a small window. Use compact message/hint and the shared Copy command control, with exact command in help and clipboard. |
| Drop target review | A shared composer-hover flag lit both Explorer and conversation. Limit composer hover to the conversation zone; Explorer tracks its own native drop targeting. |
| Contrast review | Native source-list selection keeps a clear neutral outline in Increase Contrast. Drop boundaries use the theme accent, and recovery uses caption text plus a textual error state. |
| Theme and toolbar review | The final matrix covers both window sizes, both contrasts, all ten themes and control states; native overflow handles compact toolbars. Tahoe geometry and real pointer drags remain explicit owner verification items because local GUI work is prohibited. |

Final render locations and numeric check results are recorded in the untracked lane report. The screens are `main`, `search`, `terminal-explorer`, `chat-explorer`, `explorer-drop`, `explorer-upload` and `explorer-failure`, plus `chat-explorer` and `controls-states` across every theme. Functional symbols are unchanged (`sidebar.right`, `folder`, `doc`, trailing chevrons); no new decorative glyphs or icon assets are introduced.

### Agent-assisted machine setup

The first screen has one primary Start setup action, a two-choice runtime control,
an optional target hint, Copy setup prompt and progressive manual connection controls.
The 480 pt sheet fits the 820 × 540 stage; long manual forms scroll above a fixed footer.
Health retains every check rather than hiding successful rows.

Review passes:

1. `.renders/agenthost-round1/`: both sizes and contrasts, nine setup/approval states.
   The detailed approval rows pushed its action below the small conversation viewport.
2. `.renders/agenthost-round2/`: condensed the check summary, retained a Check details
   disclosure, and verified both approval choices fit above the pinned composer.
3. `.renders/agenthost-themes/`: four principal surfaces across all ten palettes,
   both sizes and contrasts (160 frames). Strong boundaries remain visible in Increase Contrast.
4. `.renders/agenthost-mock-flow-final/`: actual Start setup key path under normal
   and high contrast. Disabled the preview sheet's background so its shortcut cannot
   answer an inbox card behind the sheet. Trace shows only the read-only setup brief.
5. `.renders/agenthost-final/`: final nine-state matrix, both appearances, sizes and
   contrasts. No new custom symbols, colors, toolbar structure or sidebar geometry.

Synthetic setup controls are covered by `app/Tests/test_host_setup.py`; they never
start a runtime or mutate hosts. Full app tests also contain model, mock mutation guards,
launch arguments, bulk-acceptance exclusion and preview coverage in HostSetupTests.

## Whole-app zoom audit

The shared zoom spans 80%, 100% and 140%. Synthetic captures include all ten palettes,
820×540 and 1440×1000 windows, normal and Increase Contrast, native titlebars, sidebar
tops, chat, approval choices, the composer, Terminal and the shortcut reference.

| Review | Finding and correction |
|---|---|
| `.renders/round-1` | Fixed 32 pt sidebar rows and count columns did not follow type; control samples were too narrow; the 148 pt Chat/Terminal selector truncated Terminal at 140%. Scale shared row/control geometry, keycap columns and selector width with type. Grow the synthetic control cells and allow shortcut titles to wrap. Native editor inset and placeholder metrics follow the same scale. |
| `.renders/round-2` | Control samples and mode labels fit. The shortcut sheet still had nested scroll viewports based on unscaled header/footer estimates; use the shared sheet scroller and measured chrome, with Zoom first in the reference. Add scaled vertical clearance to the shared composer session footer, and scale chip width caps. |
| `.renders/round-3` | Broad Settings review found a fixed 96 pt runtime label column and a long single-line hosting label truncating at 140%. Scale the runtime column and allow shared Settings labels to wrap. Dynamic keyboard zoom also exposed stale proposal widths in preview assertions; compare settled paired measurements. |
| `.renders/round-4` | Corrected Settings labels fit at all three zoom levels. A live keyboard sequence exposed a lazy-stack offset estimate leaving blank history after repeated zoom, despite valid launch-at-zoom captures. |
| `.renders/round-5` | Resolve the live-tail or visible-message ID through the native scroll proxy after zoom reflows text. Live and browsed history remain visible at 140%; the draft and Jump to latest stay intact. Regression tests exercise both paths. |
| `.renders/round-6` | Programmatically anchored selectable text could paint into native chrome. Isolate the history’s compositing group before clipping; the full toolbar remains visible. Verify the browsed state across all ten palettes, both sizes and contrasts at 140%, plus live keyboard regressions. |

Window geometry and native split-column widths stay in points. Long unit names and session chips
retain their intentional truncation and complete help; terminal content reflows at the shared font
size. App zoom updates the existing Ghostty surface. No runtime, host or service is used by previews.
