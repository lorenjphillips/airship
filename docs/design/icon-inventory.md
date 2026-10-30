# App icon inventory

Inventory of literal SF Symbol references and the complete custom glyph family. Dynamic status marks are described below. Notification UI is unchanged by this lane. Removed references below describe the audited baseline, not the current shell.

| SF Symbol | Source files | Decision |
|---|---|---|
| `arrow.clockwise` | AirshipApp.swift | Retain for functional action, file type or diagnostic |
| `arrow.down.to.line` | Sidebar.swift | Retain for functional action, file type or diagnostic |
| `arrow.left.arrow.right` | DetailPanes.swift | Remove from shell/navigation; retain only where semantically functional |
| `arrow.right.square` | AirshipApp.swift | Retain for functional action, file type or diagnostic |
| `bolt.horizontal.circle` | TerminalPane.swift | Retain for functional action, file type or diagnostic |
| `checkmark.circle` | DetailPanes.swift | Remove from shell/navigation; retain only where semantically functional |
| `checkmark.circle.fill` | ThemePicker.swift | Retain for functional action, file type or diagnostic |
| `chevron.down` | AirshipApp.swift | Retain for functional action, file type or diagnostic |
| `clock` | DecisionsView.swift, Sidebar.swift | Retain for functional action, file type or diagnostic |
| `clock.arrow.circlepath` | DetailPanes.swift | Remove from shell/navigation; retain only where semantically functional |
| `desktopcomputer` | DetailPanes.swift | Remove from shell/navigation; retain only where semantically functional |
| `exclamationmark.bubble.fill` | DecisionsView.swift | Remove from shell/navigation; retain only where semantically functional |
| `exclamationmark.circle` | Sidebar.swift | Retain for functional action, file type or diagnostic |
| `exclamationmark.triangle` | Sidebar.swift | Retain for functional action, file type or diagnostic |
| `info.circle` | Sidebar.swift | Retain for functional action, file type or diagnostic |
| `puzzlepiece.extension` | Sidebar.swift | Retain for functional action, file type or diagnostic |
| `rectangle.dashed` | Sidebar.swift | Remove from shell/navigation; retain only where semantically functional |
| `sidebar.right` | AirshipApp.swift | Retain for functional action, file type or diagnostic |
| `sparkles` | DetailPanes.swift | Remove from shell/navigation; retain only where semantically functional |
| `square.and.pencil` | Sidebar.swift | Remove from shell/navigation; retain only where semantically functional |
| `stop.circle` | AirshipApp.swift | Retain for functional action, file type or diagnostic |
| `xmark.circle` | Sidebar.swift | Retain for functional action, file type or diagnostic |

Custom `Glyph` family: chevronRight, chevronDown, chevronLeft, close, more, search, plus, minus, check, arrowRight, arrowUp, arrowDown, info, refresh, folder, file, sidebar, external, clock. Retain functional affordances; remove decorative palette info glyphs. Toolbar glyphs share a 14 pt visual box and regular weight.

Custom marks: Formation brand geometry (setup/About only); `CheckMark` diagnostic grades (retain); `PermissionMark` mode marks (retain in forms/settings/palette); `StatusGlyph` activity (replace all rings/arcs with a 6 pt dot in a fixed 16 pt column). Sidebar host mode labels have no glyph.

Additional dynamic SF Symbol references audited (ternary expressions and enum properties):

| Symbols | Source | Decision |
|---|---|---|
| `tray.full`, `arrow.left.arrow.right`, `clock.arrow.circlepath` | SidebarPage | Removed the navigation symbol property entirely |
| `hand.raised`, `checkmark.shield`, `exclamationmark.triangle.fill` | Former host mode indicator | Removed; nondefault host modes are text only |
| `exclamationmark.octagon.fill`, `exclamationmark.triangle.fill`, `arrow.right.circle` | Moves table | Retain functional move failure/attention/state indications |
| `xmark.circle`, `checkmark.circle` | History table | Retain exit result indications |
| `folder`, `doc` | Explorer | Retain file-type affordances |
| `chevron.right` | Sidebar trailing disclosures | Retain at 9 pt medium inside a 20 × 24 hit target |
| `ellipsis`, `chevron.down` | Menu triggers | Retain functional menu affordances; 14 pt regular (10 pt compact chevron) |
| `magnifyingglass` | Existing AppKit search cell | Removed; filter is text-only, toolbar search remains functional |
| Native Show/Hide Sidebar | SidebarCommands / unified toolbar | Retain system command and shortcut; one functional toolbar control |

Custom glyph call sites are the shared `GlyphView` controls, Settings steppers, command palette, Info, diagnostic marks, toast/error close/copy actions, chips with external links, Explorer navigation and the design-system gallery. Each uses the single 19-member `Glyph` enum listed above. The activity legend now uses the same dot family as the sidebar; spinner arcs remain only in explicit loading controls, never unit rows. Formation/wordmark geometry remains limited to setup/About and icon assets.

## Native conversation additions

| Symbols | Source | Decision |
|---|---|---|
| `terminal`, `pencil.line`, `doc.text`, `magnifyingglass` | ChatView tool categories | Functional shell/edit/read/search affordances, 12 pt in a fixed 16 pt column |
| `globe`, `arrow.triangle.branch`, `list.bullet`, `wrench` | ChatView tool categories | Functional web/task/plan/fallback tool affordances; no decorative usage |
| `arrow.up` | ChatView composer | Send action, shared 28 pt icon control with keyboard help |
| `ellipsis` | ChatUnitMenu | Unit actions; keeps New and Search visible in the small chat toolbar |

Thinking and tool disclosures use the existing custom chevron glyphs. Working uses a static token
accent dot plus text; no new animated status symbol or per-frame timer. Existing terminal symbols,
clipboard behavior and theme application are retained.

Machine setup reuses the existing disclosure, check marks, primary/secondary controls
and shortcut caps. No new symbol is introduced. Approval uses a text summary with
full check rows behind Check details; health uses the shared CheckRow marks.

Whole-app zoom introduces no symbols or assets. Existing plus/minus stepper glyphs, disclosure
chevrons, toolbar symbols and keycaps follow the DesignSystem type/spacing scale. Native window
controls keep their system geometry.
