# Airship for Mac: design system

The authority for everything visual and interactive in `app/`. Where it conflicts with `docs/spec/app.md`, this document wins and §11 lists the edits to make there. It never changes the data contract: every read and action is still an `airship … --json` call from `cli.md`.

Notation: sizes are points. "1px" is one device pixel (`1 / displayScale`). Keys: ⌘ command, ⇧ shift, ⌥ option, ⌃ control, ⏎ return, ⌫ delete, ⎋ escape.

---

## 1. Principles

1. **One question, answered in a glance.** The window exists to answer "does anything need me?" Needs-you is the only thing allowed to be loud; everything else is quieter than it.
2. **Quiet structure.** Spacing, type weight, soft surface tones and hairlines establish hierarchy. Inputs, selectors and secondary buttons share an inset fill; floating surfaces and Needs-you cards use distinct surface tokens.
3. **One accent, three state hues.** Every theme defines one cool accent. Green, amber and red are states, never decoration. Amber always means "attention or Full Access"; the accent is never amber.
4. **Typography is the system.** Hierarchy comes from the system text styles (`.body` 13 pt, `.headline`, `.subheadline`, `.caption`), weight and semantic colour (`.primary`, `.secondary`, `.tint`, separators). Tabular numerals wherever a number can change. Navigation is text-only; SF Symbols identify functional toolbar actions and notices; the status mark, the permission mark and the brand mark stay custom. No uppercase tracked labels in the main window.
5. **Short labels, deep ⓘ.** Labels are one to three words and fit on one line at the narrowest width. Explanations live in help tooltips; visible `Info` affordances are reserved for real risks and consequential side effects.
6. **Keyboard first, shown quietly.** Every action has a shortcut (§8), a menu item and a palette entry, all generated from one table so the four surfaces cannot disagree.
7. **Both appearances are first-class.** Every token has a hand-chosen light and dark value. Every screen is verified in both at 820×540 and 1440×1000.
8. **States are designed.** Every list, card, sheet and pane has an explicit empty, loading, error and stale state (§9).
9. **Fast, subtle motion.** 120–200 ms, ease-out, opacity and ≤ 4 pt translation. Nothing bounces. Reduce Motion removes translation and turns spinners into pulses.
10. **Native window structure, custom controls.** Keep `NavigationSplitView`, the `.sidebar` `List(selection:)`, unified toolbar, the sidebar filter, inspector, native tables and window behavior. All control visuals come from `DesignSystem/`: soft buttons, filled inputs, custom menu triggers, pill tabs and custom switches, checks, radio rows, badges and popovers. The sidebar uses neutral rounded selection and hover fills. No modal alerts (enforced by a test, §10).

On macOS 26, custom toolbar controls are uniformly 28 pt with shared glass hidden; the native sidebar, sheets and popovers own their outer corners and Increase Contrast outlines. Keep sidebar content inside native safe areas with 8 pt top clearance; on Tahoe remove only the extra 8 pt horizontal padding, omit opaque toolbar/sidebar fills, and preserve macOS 15 styling behind compiler and availability guards.

---

## 2. Tokens

All tokens live in `DesignSystem/Tokens.swift` (replacing `Palette.swift`; the `P.*` namespace is kept). `Themes.swift` defines complete chrome and terminal palettes. Observable token access and immutable dynamic NSColor providers redraw existing views when the theme changes, without replacing view identities. The table below records the original reference pair used by contract contrast tests; shipped presets are defined in `AppThemes.all`.

### 2.1 Colour

The default palettes are achromatic: Airship Dark uses 0x111111 canvas, 0x181818 sidebar, #1B1B1B surface and 0x222222 inset; text #EBEBEB / #ABABAB / 0x909090 with one restrained steel-blue accent #9CB5CE. Airship Light uses neutral paper surfaces. The legacy reference token pair below remains for contrast contracts; the shipped theme dictionaries are authoritative. Elevation order in both appearances: `canvas` (terminal) → `sidebar` (list) → `surface` (cards, inputs) → `raised` (floating). Never derive a token with opacity; use the `*Soft` tokens.

| Token | Light | Dark | Use |
|---|---|---|---|
| `canvas` | `#FFFFFF` | `#0E0F12` | window background behind the terminal; sheet body |
| `sidebar` | `#F7F7F8` | `#14151A` | the list column; terminal background; Settings rail |
| `surface` | `#FFFFFF` | `#18191D` | Needs-you cards, inputs, popup buttons |
| `inset` | `#F1F1F4` | `#1E1F24` | segmented track, code blocks, key caps, skeletons |
| `raised` | `#FFFFFF` | `#20212A` | palette, popovers, menus, toasts (always with `shadow.raised`) |
| `hover` | `#F0F0F3` | `#1C1D22` | row and quiet-button hover |
| `active` | `#E6E6EA` | `#24262C` | pressed; selected row; selected segment |
| `border` | `#E3E3E8` | `#26282F` | every hairline |
| `borderStrong` | `#CFCFD6` | `#363A42` | input and secondary-button borders; selected card outline |
| `pill` | `#FFFFFF` | `#3A3D47` | the selected segment of `ASegmented`, lifted ≥ 1.5:1 above `inset` in both appearances |
| `pillBorder` | `#E3E3E8` | `#484C56` | the pill's hairline (dark needs a lighter line than `border` to show on the pill) |
| `text` | `#17171B` | `#EDEEF1` | primary |
| `text2` | `#5E5E68` | `#9EA1AA` | secondary: metadata, labels, menu items |
| `text3` | `#6B6B74` | `#84878F` | tertiary: timestamps, counts, placeholders, key caps |
| `text4` | `#B0B0B8` | `#4C4F58` | disabled and stale only; never the sole carrier of information |
| `accent` | `#4A58D8` | `#7C88F4` | primary buttons, focus ring, links, working mark |
| `accentHover` | `#3F4CC7` | `#8F99F7` | primary hover |
| `accentActive` | `#3542B3` | `#6B78E8` | primary pressed |
| `accentText` | `#4150CF` | `#9AA4F8` | accent-coloured text on any neutral surface |
| `accentSoft` | `#EDEFFC` | `#1E2140` | drop-target tint, info chips, selected palette row |
| `onAccent` | `#FFFFFF` | `#0E0F12` | text on `accent` |
| `okFg` / `okDot` / `okSoft` | `#1C7A47` / `#22A35E` / `#E6F6EC` | `#5FD08A` / `#3DBF72` / `#13261B` | idle, done, pass |
| `warnFg` / `warnDot` / `warnSoft` | `#9A5A05` / `#DB8A12` / `#FBF1DF` | `#E8B45A` / `#E09A2A` / `#2D2412` | asked, waits, warnings, **Full Access**, stale policy |
| `badFg` / `badDot` / `badSoft` | `#C42D2D` / `#E24D4D` / `#FCE9E9` | `#F27A77` / `#E85D5B` / `#30181A` | needs you, failed, destructive, frozen move |
| `onBad` | `#FFFFFF` | `#0E0F12` | text on a `badFg` fill (armed destructive button) |
| `selection` | `accent` at 22 % | `accent` at 30 % | text selection; terminal selection |
| `scrim` | `#17171B` at 20 % | black at 45 % | behind sheets and the palette |

Each status has three values: `Fg` (text; AA on every neutral surface), `Dot` (the vivid fill of a 7 pt mark, where text contrast rules do not apply), `Soft` (chip and banner fill; its `Fg` is AA on it). Chips: `P.tone(.ok | .warn | .bad | .info | .neutral)` → `okFg/okSoft`, `warnFg/warnSoft`, `badFg/badSoft`, `accentText/accentSoft`, `text2/inset`.

**Contrast, asserted by `PaletteTests`** (WCAG 2.x, measured on the lowest-contrast surface each pair is drawn on):

| Pair | Light | Dark |
|---|---|---|
| `text` on `sidebar` / `active` | 16.7 / 14.4 | 15.7 / 13.0 |
| `text2` on `hover` / `inset` / `active` | 5.6 / 5.7 / 5.1 | 6.5 / 6.4 / 5.9 |
| `text3` on `sidebar` / `hover` / `inset` | 4.6 / 4.6 / 4.7 | 5.1 / 4.7 / 4.6 |
| `accentText` on `hover` / `accentSoft` / `active` | 5.6 / 5.6 / 5.2 | 7.2 / 6.7 / 6.5 |
| `accent` on `hover` / `accentSoft` | 5.0 / 5.0 | 5.4 / 5.0 |
| `onAccent` on `accent` / `accentHover` | 5.7 / 6.8 | 6.1 / 7.4 |
| `okFg` / `warnFg` / `badFg` on their `Soft` | 4.8 / 4.9 / 4.8 | 8.2 / 8.1 / 6.2 |
| `okFg` / `warnFg` / `badFg` on `hover` | 4.7 / 4.8 / 4.9 | 8.7 / 8.9 / 6.3 |
| `onBad` on `badFg` | 5.6 | 7.1 |

Rules the numbers imply: on a selected (`active`) row, tertiary text is drawn in `text2`, not `text3`; `text4` is exempt (≈ 2:1); hairlines are 1.2–1.7:1 by design.

**Terminal theme:** every preset carries background, foreground, cursor, selection and sixteen explicit ANSI colours (`TerminalPalette`). The terminal background matches its chrome surround. ANSI yellow remains available for terminal output; amber in app chrome is reserved for attention/Full Access.

### 2.2 Type

SF Pro Text ≤ 19 pt, SF Pro Display ≥ 20 pt (SwiftUI `.system` does this). SF Mono for anything a user might paste. `.monospacedDigit()` on every count, age, percentage and meter label.

| Style | Size / line | Weight | Tracking | Use |
|---|---|---|---|---|
| `display` | 20 / 24 | semibold | −0.4 | setup title, About |
| `title` | 15 / 20 | semibold | −0.2 | sheet titles, Settings pane titles |
| `search` | 15 / 20 | regular | 0 | the ⌘K palette's field (the one 15 pt regular text in the app) |
| `heading` | 13 / 18 | semibold | 0 | host label, card question |
| `body` | 13 / 18 | regular | 0 | rows, fields, body copy |
| `bodyMedium` | 13 / 18 | medium | 0 | unit names, button labels (md, lg) |
| `small` | 12 / 16 | regular | 0 | secondary row line, sheet body, menus, toasts, tooltips |
| `caption` | 11 / 14 | regular | 0 | metadata, timestamps, footer |
| `captionMedium` | 11 / 14 | medium | 0 | chips, sm buttons, field labels, key caps |
| `micro` | 10 / 12 | semibold, uppercase | +0.6 | group labels (ORCHESTRATORS), palette groups, section titles |
| `mono` | 12 / 16 | SF Mono regular | 0 | commands, paths, ids |
| `monoCaption` | 11 / 14 | SF Mono regular | 0 | ids inline, flags, code in popovers |
| terminal | 12 / 1.2 | SF Mono | — | 12 pt at 100%; follows whole-app zoom |

Whole-app zoom uses one persisted `ZoomState` level: 80–140% in 10% steps. ⌘+ or ⌘= increases,
⌘− decreases and ⌘0 restores 100%. Scale type, tracking, line heights, spacing and shared control
heights through the tokens; keep native window geometry and split-column widths in points.
The native composer and existing terminal surface receive the same scale.

Rules: one `title` per sheet; body copy is never bold; never two weights on one line unless one is `text2`. Rows never wrap: primary line `lineLimit(1)` tail-truncated; paths and ids middle-truncated. Card questions, dialog text and banners wrap to 3 lines, then an inline "more".

### 2.3 Spacing

4 pt base. Allowed: `2 4 6 8 12 16 20 24 32 40`.

| Name | Value | Use |
|---|---|---|
| `gutter` | 16 | list left/right inset; Settings and sheet side padding is 20 |
| `markCol` | 24 | leading column holding the 16 pt status mark; text starts at `gutter + markCol + 8 = 48` |
| `rowH1` / `rowH2` / `rowH3` | 32 / 44 / 60 | one line / two lines / two lines + one chip row |
| `headerH` | 44 | palette input row and sheet title rows |
| `hostH` | 36 | host header row |
| `groupH` | 24 | ORCHESTRATORS / LANES / AGENTS label row |
| `sectionGap` | 12 | between host sections; between Needs-you and the first host |
| `cardPad` / `cardGap` | 12 / 8 | inside and between Needs-you cards |
| `controlGap` | 8 | between buttons |
| `formGap` | 12 | between fields in a sheet |
| `sheetPad` | 20 | sheet inner padding |

The sidebar uses one 24 pt gutter on macOS 15 and a 16 pt native gutter on macOS 26 for the search field, selection pills and host headers. Labels sit 8 pt inside the row pill. Unit status gets a fixed 16 pt slot plus 8 pt gap; children indent one 16 pt step. Disclosures trail and never move the leading edge. Host headers are 11 pt semibold; sidebar secondary text is 11 pt regular; detail cards use a separate 20 pt page inset.

### 2.4 Radius

| Name | Value | Use |
|---|---|---|
| `r1` | 3 | chips, key caps, meter bars, inline code |
| `r2` | 7 | buttons, inputs, segmented, row hover/selection, menu rows |
| `r3` | 8 | cards, toasts, banners, popovers |
| `r4` | 10 | sheets, palette |
| `full` | 999 | dots, badges |

Always `.continuous`.

### 2.5 Borders and focus

- Hairline: 1px `border`. Column divider, header/footer edges, section dividers (inset `gutter` from both edges), card outline, palette outline.
- Strong: 1px `borderStrong`. Inputs at rest, secondary buttons, selected card.
- Attention: 1px `badFg` at 45 % for dialog cards and frozen moves; fill stays `surface`.
- Focus ring: 2 pt `accent` outside the control with a 1px `canvas` gap, radius + 2. Inputs additionally turn their border `accent`. Rings draw only after keyboard navigation (⇥ or an arrow key; a click hides them again, as macOS does), so a sheet never opens with a ring on its first control; `AFocus` tracks this and `AIRSHIP_FOCUS_RING=1` forces rings in previews.
- No inner shadows; no 2 pt borders except the focus ring; the dark theme never lightens a border to fake elevation.

### 2.6 Elevation

| Token | Light | Dark | Use |
|---|---|---|---|
| `shadow.none` | — | — | rows, cards, chips, buttons |
| `shadow.raised` | `0 1 2 rgba(23,23,27,.06)` + `0 8 24 rgba(23,23,27,.10)` | `0 1 2 rgba(0,0,0,.40)` + `0 8 24 rgba(0,0,0,.50)` | popovers, menus, toasts |
| `shadow.float` | `0 16 48 rgba(23,23,27,.18)` + hairline | `0 16 48 rgba(0,0,0,.60)` + hairline | palette, sheets |

### 2.7 Motion

| Token | Duration / curve | Use |
|---|---|---|
| `m.hover` | 120 ms ease-out | hover fills, text colour, segmented pill slide |
| `m.fast` | 160 ms ease-out | chips, row insert/remove (opacity + 4 pt y), disclosure chevron |
| `m.panel` | 200 ms ease-out | terminal pane width; the Explorer drawer (§5.4); palette and popover (opacity 0→1, scale 0.98→1, y −4→0); toast (y +8→0) |
| `m.exit` | 120 ms ease-in | everything leaving |
| `m.spin` | 1.2 s linear, repeating | working arc |
| `m.pulse` | 1.6 s ease-in-out, opacity 0.5↔1 | reconnecting dot; Reduce-Motion spinner |
| `m.arm` | 4 s linear | inline-confirm window |

Reduce Motion: no translation or scale; durations halve; `m.spin` → `m.pulse`.

### 2.8 Glyphs

Sidebar navigation has no glyphs. SF Symbols are used only for functional toolbar actions and diagnostics. Toolbar icons share a 14 pt visual box and regular weight. The custom hairline glyph set drawn as `Path`s, 1.5 pt stroke, round caps, in a 12 pt box (`sm`) or 16 pt (`md`): `chevronRight`, `chevronDown`, `close`, `more` (three 2 pt dots), `search`, `plus`, `check`, `arrowRight`, `arrowUp`, `info` (ring + dot + stem), `refresh` (open arc + head), `folder`, `file` (page with a folded corner), `sidebar` (rounded panel with a left column), `external`. Colour `text2`, hover `text`. They appear only in icon buttons, inputs and list affordances, never as decoration.

### 2.9 Curated themes

`DesignSystem/Themes.swift` is the palette authority. All ten palettes are original Airship work, shipped under the repository's MIT license; no external theme assets or catalogue code are copied. Names describe their colour families rather than claiming exact compatibility with another theme.

| Id | Name | Family |
|---|---|---|
| `airship-dark` | Airship Dark | neutral charcoal (first-launch default) |
| `airship-light` | Airship Light | neutral paper (light pair) |
| `midnight` | Midnight | deep blue |
| `graphite` | Graphite | carbon neutral |
| `velvet` | Velvet | violet nocturne |
| `fjord` | Fjord | arctic slate |
| `solar-dark` | Solar Dark | petrol and parchment |
| `solar-light` | Solar Light | paper and sea glass |
| `grove` | Grove | earthy olive |
| `cyber-wave` | Cyber Wave | electric dusk, subtle cool gradient |

Each preset defines every `P` chrome token, including surfaces, text tiers, borders, selection, accent and status colours, plus an independent terminal palette. Text tiers and button labels meet 4.5:1 contrast. Presets share the amber attention semantics; neither accents nor decorative gradients are orange. View › Theme and ⌘K “Theme: <name>” use the same persistence path as Settings. Theme updates redraw existing controls and update the existing Ghostty controller, preserving attachment, scrollback, selection and zoom.

---

## 3. Components (`DesignSystem/`)

Files: `Tokens`, `Glyphs`, `Buttons`, `Controls`, `Rows`, `Chips`, `Marks`, `Info`, `Sheet`, `Toast`, `States`, `KeyCap`, `CommandPalette`. Names below are the names code uses.

### 3.1 `AButton(label, kind:, size:, key:, loading:)`

Sizes: `sm` 24 h / 8 pad / `captionMedium`; `md` 28 / 12 / `bodyMedium`; `lg` 32 / 16 / `bodyMedium`. Min width 64 for `md`/`lg`. Radius `r2`. Label never wraps. Optional trailing `KeyCap` at 60 % opacity at every size (full strength and always visible for Stop and toast recovery; the 14 pt `compact` cap at `sm`, so a toast's Undo ⌘Z, a Copy ⇧⌘C and an inline Send ⏎ show their keys); hidden only below a 360 pt column. Optional leading `glyph` from §2.8 in the label colour (a typed "+" is never a glyph).

| Kind | Rest | Hover | Pressed |
|---|---|---|---|
| `primary` | `accent` / `onAccent` | `accentHover` | `accentActive` |
| `secondary` | `inset` / `text` / 1px `border` | `hover` | `active` |
| `quiet` | none / `text2` | `hover`, text `text` | `active` |
| `destructive` | none / `badFg` / 1px `badFg` 40 % | `badSoft` | `badSoft`, border 100 % |
| `destructiveFilled` | `badFg` / `onBad` | darken 6 % | darken 10 % |
| `link` | none / `accentText`, no padding | underline | — |

States: disabled = 40 % opacity, no hover; `loading` replaces the label with a 12 pt arc in the label colour and freezes the width; focus ring per §2.5. `.help()` is mandatory and includes the key: `"Reconnect  ⌘R"`. Exactly one `primary` per sheet or card. `destructiveFilled` is reserved for confirmed destructive sheet actions.

**Reversible unit actions**: Stop and Close to History use `AButton` / `AMenu` and act immediately. Every Stop/Close control carries its catalog keycap, including the composer and toolbar. The 30-second toast offers Restart / Bring back with ⌘Z while visible. Stop keeps the unit; Close archives it. Permanent Forget and bulk Accept All retain their existing confirmation. No modal alerts anywhere in the app.

### 3.2 `AIconButton(glyph, size:)`

24 × 24 (`sm`) or 28 × 28 (`md`), radius `r2`, glyph `text2` → `text` on `hover`. Always `.help("Close  ⌘W")`. Used only for close, reconnect, more, info, search, clear, folder.

### 3.3 `ASegmented`

Track `inset`, radius `r2`, height 24 (`sm`) or 28 (`md`), 2 pt inner padding. Selected segment: a `pill` with a 1px `pillBorder` hairline in both appearances (light: white on `#F1F1F4`; dark: `#3A3D47` on `#1E1F24`, 1.5:1, so the state never rests on text weight alone), `text` medium; others `text2`. Pill slides with `m.hover`. ←/→ move when focused; ⌘1–n select inside the owning sheet. Max 4 segments; beyond that `APopup`.

### 3.4 `AField`, `ATextArea`

Height 28, radius `r2`, `inset` fill, 1px `border`, 8 pt side padding, `body`, placeholder `text3`. Label above in `captionMedium` `text2` with a 4 pt gap and an optional trailing `Info`. Focus per §2.5. Error: border `badFg`, one `caption` line in `badFg` beneath; errors appear after blur or submit. Optional leading `search`/`folder` glyph, trailing clear `×`. Text area: 2–6 lines then scrolls. `mono` variant for ids, refs, paths.

### 3.5 `ASwitch`, `ACheck`

Switch 26 × 16, track `borderStrong` → `accent`, knob 12 pt white, `m.hover`. Check 14 × 14 radius `r1`, `borderStrong`, checked `accent` fill + `check` glyph in `onAccent`. Label `body` to the right; the whole row is the hit target; Space toggles. An `Info` follows any label that needs explanation.

### 3.6 `APopup`

A `secondary` button with a left-aligned value and a trailing `chevronDown`; opens a native `Menu` behind a custom trigger, or custom popover content when the chooser is richer than a list (the session bar's Model chip opens `ModelControls`). Shows the value, never the label. The label sits above the control in `captionMedium` `text2` (the sheet form idiom of §3.4, so Model · Effort · Applies line up); `stacked: false` puts it to the left for inline rows. Width hugs content, max 240 (the Model row widens it to 340 so the id, effort, context and chip fit). An inherited value is `muted` (`text2` at full opacity, never a dimmed button, which reads as disabled) with a neutral `badge` chip ("default") after it.

### 3.7 `AMenu`

Native `NSMenu` for the context menu and the menu bar (they are a discoverability layer). Keyboard-accessible `AMenu` (`raised`, `r3`, `shadow.raised`, 6 pt padding, 28 h rows, `small`, hover `hover`, key caps right-aligned in `text3`) for rich popovers and more menus; standard selectors use native Menu navigation. Destructive items last after a separator, drawn `badFg`; disabled items `text4` with the reason as tooltip. Submenus open right with `chevronRight`.

### 3.8 `AChip(text, tone:, hint:, url:)`

18 h, 6 pt side padding, `r1`, `captionMedium`, tone per §2.1. With `url`: trailing 10 pt `external` glyph, opens in the browser. Max width 160, tail-truncated. Chips never carry other icons or wrap.

### 3.9 Marks

- **`StatusMark(activity)`**: one 6 pt dot in a fixed 16 × 16 slot for every state. Working/starting/refreshing pulse subtly at 1.6 s; Reduce Motion keeps them still. State is colour plus the two-line `ActivityInfo.tooltip`, never ring/dash/arc variants. Stale marks dim and stop pulsing.
- **`PermissionMark(mode)`**: a 7 pt mark, always paired with its label (`captionMedium`): `ask` = 1.25 pt ring `text3`, "Asks first"; `auto` = filled dot `text3`, "Auto-review"; `unattended` = filled dot `warnFg`, "Full Access", on a `warnSoft` pill (20 h, `r2`, 6 pt padding) with `warnFg` text. Stale or degraded policy appends a 4 pt `warnDot` whose tooltip says which. Wherever it is clickable it sits on an `APill` (below) that opens the Permissions sheet. Forms, Settings and palette retain every label. Sidebar headers omit Asks first; Auto-review is quiet text and Full Access is amber, including collapsed headers.
- **`APill(help:, key:) { … }`**: the clickable pill around a mark or a short label: 20 h, `r2`, hover `hover`, pressed `active`, focus ring, mandatory tooltip with the key. Settings' and sheets' permission cells (`PermissionBadge`) are `APill`s; the main window's host headers show the mode natively (§6.4).
- **`CheckMark(grade)`**: 14 pt rings: fail `badFg` + `close`; wait `warnFg` + clock hand; warn `warnFg` + dot; info `text3` ring; pass `okFg` + `check`.
- **`Badge(count)`**: 16 h pill `full`, `badFg` fill, `onBad` `captionMedium`; Needs-you count and the Dock badge mirror.

### 3.10 `Info(text, code:, link:)`

The `info` glyph in `text3` (`text2` on hover), placed 4 pt after the label it explains, centred on the x-height. Two sizes, chosen by the text it follows: `md` (14 pt ring, 1.25 pt stroke) after `body`, `bodyMedium`, `heading` and `title`; `sm` (12 pt ring, 1 pt stroke) after `small`, `caption`, `captionMedium`, `micro` and mono text, where the 14 pt ring would be taller than the cap height and the heaviest thing on the line. `ALabel`, `ABlockLabel`, `ANote`, `ABanner` and the Settings row label pick `sm` themselves (`InfoSize.after(style)`); both sizes keep an 18 pt hit box. Hover 400 ms → tooltip; click or ⏎ → `raised` popover (`r3`, `shadow.raised`, 10 × 12 padding, max width 280, `small` `text`, optional `monoCaption` block, optional "Learn more" link). ⎋ or click-outside closes. VoiceOver: "info, <text>". Use visible Info only for consequences, risk and safety tradeoffs. Ordinary explanations remain help tooltips.

### 3.11 Rows and disclosures

The native `List`, `Table` and disclosure containers retain selection, focus and keyboard behavior. `ASidebarRow` paints neutral rounded selection/hover fills; `ACount` supplies a 28 pt right-aligned, unfilled 11 pt SF Mono count column; `ASectionHeader` supplies sentence-case section labels; `ASurface` supplies cards/popovers. Sidebar rows are 32 pt with 13 pt text and one 16 pt indent step per nesting level. `ATableFinish` provides a 20 pt inset and adapts native column widths to the available viewport.

`ADisclosure` (setup screen, check lists): 28 h `quiet` row, 10 pt `chevronRight` rotating 90° (`m.fast`), `small` `text2` label ("Files written · 3"), trailing count tabular. ←/→ collapse/expand when selected. Content indents to x = 48.

### 3.12 `ASheet(title, width:)`

Height: the body measures its content and the sheet fits it; the body scrolls only past window − 32 (minus the title row and footer). A one-field sheet is a one-field sheet.

```
title (title 15) ···································· [Info optional]
───────────────────────────── hairline
body (scrolls, 20 pt padding; max height = window − 80)
───────────────────────────── hairline
[destructive/quiet left]            [Cancel ⎋] [Primary ⌘⏎]
```

Widths: `narrow` and `default` 480, `wide` 600; `ASheet` itself clamps to the presenting window − 32 (never below 280), reading the width the presenter publishes (`sheetPresenterWidth`: the main and Settings windows and the preview stage) or, failing that, the sheet's parent window. The Keyboard sheet drops to one column when its body is narrower than 440. `canvas` fill, `r4`, `shadow.float`, `scrim` behind; `m.panel` in, `m.exit` out. Buttons `md`, 8 pt gap, key caps shown. ⎋ or ⌘. cancels; ⏎ runs the primary unless a text area is focused (then ⌘⏎). Busy: the primary shows the arc, the body drops to 60 %, Cancel stays live. Errors render as an `ErrorBlock` above the button row, never as a toast while the sheet is open.

### 3.13 `KeyCap`

`captionMedium` in a 16 h box (min 16 w), `r1`, `inset` fill, 1px `border`, `text3`; the `compact` form is a 14 h box with 3 pt side padding, used by `sm` buttons. Modifier order ⌃ ⌥ ⇧ ⌘, then the key. Escape is written **esc** (U+238B renders as a circled arrow in SF Pro and reads as reload), space "Space", tab "Tab"; the table keeps the symbols and the spoken form says "escape". Appears in menus (system-drawn), palette rows (right column), tooltips (as text, two spaces before the key), sheet action rows (60 %), the ⌘/ reference. Never in body copy.

### 3.14 `AToast`

Bottom-centre of the detail column, 16 pt above its edge, width min(480, column − 40), `raised`, `r3`, `shadow.raised`, 10 × 12 padding, a 3 pt left bar in `okDot` / `warnDot` / `badDot`: errors are `bad`, an armed two-step confirm is `warn`, every other toast is a success in `ok`. One `small` line; errors add a `caption` `text2` hint and a `mono` command with "Copy ⇧⌘C" (the chord is bound on the button itself, as on an `ErrorBlock` and a check row, so it fires wherever the button is). Trailing `sm` `quiet` actions ("Undo ⌘Z", "Send when ready") with their compact caps, and `close`. The component owns its height (`fixedSize` vertical). Auto-dismiss 6 s; 30 s for Undo / Restart / Bring back; never for errors. One toast at a time, the newer replaces with `m.fast`. ⎋ or ⌘. dismisses when nothing else is focused. Copy rule: verb first, no trailing period ("Restarted planner"; "Saved · box-a applies it when reachable"); a success with no message shows nothing, and `Store.action` shows no bare "Done" at all while a sheet is open or when the caller passes `silent` (sheets load their previews through `cli.run`, never `action`).

### 3.15 `ABanner(tone:)`

Full-width inside the gutter, `warnSoft` / `accentSoft`, `r3`, 10 × 12 padding, one `small` line + optional `Info` (centred on that first line, even when a `caption` detail line follows) + up to two `sm` `quiet` actions on the same line (wrap below 380 pt) + `close`. Used for the evacuate offer and the framework warning.

### 3.16 `ErrorBlock`, `EmptyBlock`, `LoadingBlock`

- `ErrorBlock`: 1px `badFg` 40 % outline, `r3`, 12 pt padding; `small` `badFg` (envelope `message`), `small` `text2` (`hint`), a `mono` command line with "Copy ⇧⌘C" (bound on the button, so it works inside a sheet) when the hint contains one, optional `secondary` "Try again". Never a red fill.
- `EmptyState` centers one compact group horizontally and vertically in the available detail area, with symmetric gutters and centered multiline text. The message sits above centered actions with a 16 pt gap and 8 pt between buttons; actions stack when the row cannot fit. `EmptyBlock` uses this same container with its existing `heading` title, optional `small` `text2` detail, 12 pt action gap, secondary `sm` buttons and key caps. In content-sized surfaces it keeps its natural height. No illustration.
- `LoadingBlock`: three skeleton rows (`inset` bars 12 h, widths 60/40/50 %, `m.pulse`), shown only after 300 ms. Never a centred spinner for lists; feed frames keep the last rows instead.

### 3.17 `CheckList`

Rows 28 h min: `CheckMark` at x = 0, heading `small` `text`, detail `small` `text2`, remedy `small`, command as `mono` chip with "Copy fix ⇧⌘C" `sm` `quiet`. Grouped fail → wait → warn → info; pass collapsed into an `ADisclosure` "N passed". All non-pass empty: one `okFg` line "All N checks passed". The Swift side formats raw values it receives (`True` → "yes", `(3, 7)` → "3.7", `None` → "—").

### 3.18 `CommandPalette` (⌘K)

Width min(560, window − 32), top offset 48, `raised`, `r4`, `shadow.float`, 1px `border`, `scrim`. Input row 44 h: `search` glyph `text3`, the field in `search` (15 / 20 regular), placeholder "Search or type a command…", trailing `⎋` cap. Results: up to 8 visible rows of 32 h; with an empty query, grouped under sentence-case `.subheadline` semibold `.secondary` headers Create · Needs you · Units · Hosts · Other Terminals · History (search only) · Airship; with a query, one ranked list. Row: leading 16 pt mark (status mark, permission mark, `plus`; utility commands have no decorative mark), title `body`, subtitle `caption` `text2` after `·`, right: group `micro` `text3` then key caps. A cap names only a chord that runs that exact command: Needs-you rows carry none (⌥⌘J is "Next decision", not a chord to one decision). Selected: neutral `active` pill. Destructive entries draw `badFg`; Stop and Close run on the first activation and retain their visible catalog caps. A query matching a role's `ref.pattern` puts "<Role> <ref>" entries first with an `info` chip "lane". Footer 28 h `caption` `text3`: `↑↓` · `⏎ run` · `⌘⏎ run and keep open` · `⎋`. ⎋ or ⌘. closes. Empty: "No matches" centred in 80 h. Every §8 action is a palette entry with its key cap, including Appearance: System / Light / Dark (⌃⌘1–3) and App icon: <name>.

---

### 3.19 Quit HUD (`HoldToQuit.swift`)

A ⌘Q tap never quits (app.md §13). It shows a borderless, non-activating panel centred on the key window's screen, above full-screen apps and on every Space, ignoring the mouse: 248 × 76, `r4`, behind-window `hudWindow` blur, 1px `border`, the system shadow. "Hold ⌘Q to Quit" `title` `text`, 12 pt above a 176 × 4 capsule bar (`border` track, `accent` fill) that fills linearly over 1 s while ⌘Q is held. Holding to the end quits. Letting go of Q or ⌘ (or the app losing focus) first empties the bar with `m.exit` and the panel fades out 1.5 s later; a new press restarts it. Fades in over 120 ms and out over 200 ms (halved under Reduce Motion). Key repeats never reach the menu bar. Quit chosen with the mouse (Airship › Quit, the Dock) quits at once. Settings → General → "Hold ⌘Q to quit" (on by default) turns it off.

## 4. Brand

The mark is **Formation**: three identical upward chevrons in a triangular formation. It represents independent units working together. The canonical geometry lives in `Icon/Mark.swift`, shared with SwiftUI and iOS. `Icon/export.swift` exports the matching SVG paths and marketing PNGs; `Icon/render.swift` produces the Mac icon family. Run `brand/generate.sh` after changing geometry. Usage rules are in `brand/README.md`.

### 4.1 The mark: Formation

Each chevron is the same six-point polygon, translated only. On the 24-unit canvas, its width is 8, rise 4 and vertical thickness 3.2. All diagonals are 45 degrees. The upper origin is (8, 2.7); the lower origins are (2.8, 11.70666) and (13.2, 11.70666). The three module centers form an equilateral triangle: horizontal step 5.2, vertical step `5.2 × √3`. The overall bounds are 18.4 × 16.20666 units. The centerline is x = 12; the asymmetric top/bottom canvas padding optically balances the triangular group.

All six corners have a 0.16-unit fillet. The small variant uses thickness 3.6 and square corners; tiny uses 3.8. Shape, angle, scale and orientation are identical across the three modules. Never move, rotate, stretch or resize one module independently. Clear space is a quarter of the visible mark's height. Use one colour; `text` in chrome, paper on dark and ink on light. Accent is allowed only for a standalone mark.

At 16 and 32 px the Mac icon renderer uses explicit whole-pixel modules. Each size repeats exactly the same module three times. At 16 px the 4 × 3 module rows are `(2,0), (4,0), (4,2)` at origins (6,4), (3,8), (9,8). At 32 px the 8 × 7 rows are `(2,0), (4,0), (6,0), (8,0), (8,2), (8,4), (8,6)` at (12,6), (6,16), (18,16). Each row is `(width, central notch)`. The renderer saves magnified pixel proofs under `.build/`.

### 4.2 Wordmark

Brand surfaces (site, README, DMG, About, social) use `brand/wordmark.svg`: lowercase Manrope SemiBold (600), with −0.015 em tracking and custom 45° cuts on both i dots. All other glyph proportions remain those of the typeface. CoreText converts it to filled outlines on an 18.3-unit-high canvas. No font is embedded or required at display time, and there is no raster image inside the SVG. Source font and OFL license are in `app/Icon/Fonts/`; `generate-wordmark.sh` reproduces the paths. Lockups: horizontal (mark 16 u tall, vertically centered on the 18.3 u wordmark, gap 5.2 u) and stacked (mark 26 u, gap 7 u, centred), both in `brand/`. The wordmark is never set in the accent and never uppercase.

In-app the wordmark uses the same filled outlines: `Icon/Mark.swift` carries the wordmark's path data (`BrandWordmark`, verbatim from `brand/wordmark.svg`) beside the mark's geometry, and one component, `BrandLockup`, draws both lockups in `P.text`. The main window carries no wordmark (its title is the selection's name); About shows the stacked lockup with the mark 48 pt tall (26 units, so 1.85 pt per unit); the setup screen shows the mark alone at 24 pt. Nowhere else; no watermarks in empty states.

### 4.3 App icon: Ink (default)

Apple's 1024 grid: an 824 px tile at (100, 100) with continuous (three-segment Bézier) corners of radius 184, drawn by `Icon/render.swift`. Tile: vertical gradient `#1C1C23` (top) → `#0E0E12` (bottom), a 1 px inner highlight (white 8 %, strongest at the top edge) and, at 128 px and above, a soft shadow under the tile (black 28 %, blur 24, y −10) as the Dock expects. Mark `fill` in `#F5F5F7`, overall width 590 px, centred on the 24-unit canvas, under a soft shadow (black 22 %, blur 14, y −6). No texture, gloss or highlight blob. At 16 and 32 px the pixel grids of §4.1 replace the geometry and shadows and the highlight drop. Sizes 16–1024 (+@2x). Ships as `Resources/Airship.icns`; `CFBundleIconFile` stays `Airship`; `Icon/icon-1024.png` is the marketing export.

Regenerate from `app/`: `swiftc -O -o .build/render-icon Icon/Mark.swift Icon/render.swift && .build/render-icon` (also `build.sh --icon`).

### 4.4 Alternate icons (Settings → Appearance → App icon)

Same geometry; only tile and mark change. Rendered ahead of time by `Icon/render.swift` into `Resources/AppIcons/<id>.icns` (16–1024 reps, what the app applies) and `<id>.png` (1024, for docs), copied into the bundle by `build.sh` and `Package.swift`:

| Id | Name | Tile | Mark |
|---|---|---|---|
| `ink` | Ink (default) | `#1C1C23` → `#0E0E12`, inner highlight white 8 % | `#F5F5F7` fill |
| `paper` | Paper | `#FAFAFA` → `#EFEFF1`, inner stroke black 6 % | `#17171B` fill |
| `graphite` | Graphite | `#9C9CA5` → `#7A7A83`, inner highlight white 12 % | `#1B1B20` fill (a mid-grey tile with the dark mark, so it stays apart from Ink at 16 and 32 px) |
| `indigo` | Indigo | `#5563E3` → `#3542B3` | `#FFFFFF` fill |
| `dusk` | Dusk | vertical `#1B1F3B` (0 %) → `#2B2A4A` (55 %) → `#C86B4A` (100 %) | `#FFF4E8` fill |
| `blueprint` | Blueprint | `#2440A7` flat with a 64 px grid at white 7 % (2 px lines) | `outline`, 0.65 u (≈ 21 px) stroke, `#FFFFFF`; filled at ≤ 32 px |

Dusk is the only warm colour in the system and appears nowhere else.

Behaviour (`DesignSystem/AppIconManager.swift`): choosing a tile sets `NSApp.applicationIconImage` immediately (the default resets it to the bundle's own icon) and stores `appIcon` in `UserDefaults`; `AppIconManager.applyStored()` runs at launch right after `Appearance.applyStored()`, before the first window. Unknown ids fall back to Ink. `AIRSHIP_ICON=<id>` previews one.

**Why runtime-only.** Both ways of changing the icon Finder shows for a non-running app invalidate the signature: `NSWorkspace.setIcon(_:forFile:)` writes an `Icon\r` resource-fork file and Finder flags into the bundle root, after which `codesign --verify --strict` fails with "resource fork, Finder information, or similar detritus not allowed" (verified on an ad-hoc-signed test bundle); swapping `Contents/Resources/Airship.icns` breaks the sealed resource hash the same way, and a notarized app then fails Gatekeeper. So the choice applies to the Dock, ⌘-Tab, window and About while running; Finder and Launchpad keep showing Ink, which the picker states in an `Info` ("Dock and window icon · Finder and Launchpad keep showing the default").

Picker (`DesignSystem/AppIconPicker.swift`): 48 pt tiles with names in `caption` (`captionMedium` `text` for the current one) in one row (`AFlow`, 8 pt gaps) on an `inset` `r3` well; the Settings row is `stacked` (label above the well, the well spans the pane) so six tiles never wrap into a 4 + 2 split inside the 300 pt control column; every tile has a hairline `border` ring (so Paper reads as a tile on a light canvas) and the current one `borderStrong`; hover shows `hover` behind a tile; the keyboard cursor carries the focus ring; ←/→ move, Space or ⏎ applies, click applies. The explanation lives on the Settings row's `Info`, not under the picker. Without bundled assets (a bare `swift build`) each tile shows the mark on a `surface` square so the layout still holds. The ⌘K "App icon: …" commands call the same `AppIconManager.select`.

---

## 5. Layout and resizing

### 5.1 Window

- One main window with a standard title bar and a **unified toolbar** (`WindowGroup` + `.windowToolbarStyle(.unified)`), split by a `NavigationSplitView`: the sidebar (min 220, ideal 260, max 380, system vibrancy) and the detail its selection drives. View › Show/Hide Sidebar (⌃⌘S) and the toolbar's sidebar button come from `SidebarCommands`; the state persists. ⌘B stays with text editing (§8.4).
- The window title is the selected item’s name (`.navigationTitle`), with no subtitle. Host, state and duration live in Details and tooltips.
- Minimum 700 × 440; default 1180 × 760. No custom header or footer bars, no wordmark bar, nothing centred in a capped column.
- Settings: its own window, 720 × 560, fixed width, height 480–800, reopens on the last pane.
- Sheets per §3.12; popovers flip to stay on screen; palette per §3.18.

### 5.2 Content rules

- Detail pages are **leading-aligned** with the standard 20 pt margins; readable content (the Needs-you cards) caps at 760 and stays on the leading edge. Empty pages use the shared `EmptyState` to center one short line and relevant actions horizontally and vertically in the detail area.
- Nothing is wider than its column. Labels are one line and truncate (tail for names, middle for paths); tables shrink their columns to their minimums.
- Every row in the sidebar is one line (§6.4).

### 5.3 Terminal pane

Chat is the selected unit’s default (§13). In Terminal mode the session fills the detail edge to edge on the terminal's own background, inset 10 pt left and 6 pt top so text never touches the window edge. The unit's actions remain toolbar items (§6.1). A quiet session bar sits above the surface: five 24 pt composer chips (kind, runtime, host, folder, model), 4 pt apart, with 12 pt side insets and 6 pt vertical padding. Paths and model ids truncate before widening the row; narrow panes scroll horizontally. A submitted session collapses to a 24 pt metadata line and Session disclosure. A click on a sidebar row opens its conversation ready to type; ↑ ↓ through the sidebar open it without taking the keyboard; the toolbar switches to Terminal; ⌥⌘→ focuses it, ⌥⌘← returns to the sidebar. Disconnected: one bar at the top of the surface (`.bar` material, an orange `bolt.horizontal.circle`, "Attach ended · the unit keeps running", a "Reconnect" button, ⌘R); the last output stays visible beneath. Mock mode renders the synthetic text unchanged.

### 5.4 Explorer

The window's native **inspector** column (`.inspector`, min 200, ideal 260, max 420), toggled by the trailing `sidebar.right` control and View › Show Explorer (⇧⌘E). On Tahoe place the inspector outside `NavigationSplitView` for a full-height trailing panel; its toggle belongs to the inspector toolbar while open and the last main toolbar position while closed. Keep the native rounded inset frame, material and Increase Contrast outline; do not paint a rectangular sidebar fill. The system persists resized width. macOS 15 keeps the detail's under-toolbar presentation.

Use the same `.sidebar` List, 32 pt row height, 13 pt labels, 11 pt secondary text and semibold root header as the leading source list. Neutral selection and contrast-aware outlines come from `ASidebarRow`. Child rows indent 16 pt; disclosure controls trail, matching host/unit disclosures. The root header offers Show Hidden Files and Reveal the Unit’s Folder. Files and folders retain functional symbols, middle truncation and native selection, including multiple selection. The local unit folder carries the unit name when space permits; narrow rows keep the filename and expose unit context in help. Root, files and context actions follow app.md §11.3.

Explorer, conversation and composer accept file batches; Terminal also accepts folders. Explorer routes to the visible Chat or Terminal mode; its footer states the destination. An accent outline and short destination label mark a drop target; Terminal draws an accent outline. Chat stages typed attachment chips in the existing draft, with upload progress on Send. Terminal inserts remote paths only after upload completes. Inline progress and failures use theme tokens, with message, hint and a copyable command. Switching units never inserts into the new selection. Keep composer integration limited to the shared drop modifier, native text-view URL interception and inline transfer feedback.

---

## 6. Screens

Each section gives structure, final copy and keys. Behaviour not mentioned is unchanged from `app.md`.

### 6.1 Sidebar

Native `.sidebar` `List(selection:)` with custom chrome. The filter (`SidebarFilter`) is a plain SwiftUI field in the list's top safe-area inset: 28 h, 13 regular, `inset` fill, 0.5 pt `border` (1 pt `borderStrong` under Increase Contrast, 1 pt accent when focused), radius 7, a search glyph and a clear button, on the same gutter as the rows (24 pt on macOS 15, 16 pt on macOS 26). ⌘F focuses it when the sidebar has focus; in Chat it opens conversation find; ⎋ clears it, then leaves it. On macOS 15 the sidebar background fills the whole column; the split view draws the only divider. Explicit positive safe-area padding leaves at least 8 pt below the titlebar and before the first row, including Increase Contrast. The field and selection pill share one width. Needs You, Moves and History are text-only 32 h rows with a 28 pt right-aligned SF Mono count column. Attention is amber; ordinary counts are tertiary. New is a 28 h text toolbar button.

Host headings are 11 pt semibold; only the name appears for the default Asks first mode. Auto-review is quiet 11 pt text; Full Access is amber. Permission tooltips, Permissions sheet and palette retain all modes. Disclosure buttons trail; root units use a fixed 16 pt dot column and 8 pt gap, children one 16 pt indent. Other Terminals groups sessions outside Airship, with host-specific help, count and trailing disclosure. No other sidebar type sizes.

### 6.2 Needs you

- The detail page for the sidebar's "Needs You" (`tray.full`, badge = open items). A leading-aligned scrolling column (20 pt margins, max 1080, 12 pt between cards); the evacuate offer banner sits on top when there is one.
- **Cards** (`InboxCard`: `ASurface`, token hairline border, 8 pt radius, 10 pt padding). The **current** card (the selected decision, else the first item) carries a subtle `borderStrong` outline; its primary button is `AButton(primary)` and answers ⌘⏎, and the digits 1–9 choose its alternatives. Every other primary uses the custom secondary style.
- **Decision card**: question 13 pt semibold (4 lines, then Show More); one 11 pt meta line; quiet Context disclosure; the recommended answer as the primary button followed by alternatives and Reply…. A custom answer field appears only after Reply…. Moving answers queue; queued state stays inline.
- **Dialog card**: the dialog text is the question, followed by one meta line and its options plus Open Terminal. Login and trust dialogs offer only the terminal.
- Nothing to answer: “You’re all caught up.”; nothing running: “Ready for your first agent.” with New agent, Take the tour, and Add machine…; no hosts: “Set up this Mac to get started.” with Set up this Mac. No stock illustration or repeated heading.

### 6.3 Moves

The detail page for Moves, with a text-only sidebar entry and attention count. A native `Table`: **Unit** (an orange `exclamationmark.triangle.fill`, red `exclamationmark.octagon.fill` when frozen, `arrow.right.circle` while running; the app.md §9.4 explanation as tooltip) · **Route** ("Box A → Box B") · **State** ("Frozen at verifying" red, "Rolled back at starting" / "Cleanup pending" orange, "Moving · copying") · **When** ("4m ago", "back at 14:32" for a self-healing frozen move) · **Actions**, a custom small primary action with a quiet options menu: rolled back → Retry (menu: Another Host ›, Details); frozen → Retry (menu: Bring Back…, a `narrow` sheet §6.8, and Details); cleanup pending → Finish; running → Details. Stuck moves sort first. Double-click or ⏎ opens Details; the row menu adds Copy Remedy (⇧⌘C). Empty: "No Moves".

### 6.4 Sidebar: hosts and units

Top section: text-only Needs You · Moves · History. New is in the toolbar. Hosts retain their inventory order. Header: host name, nondefault permission text, trailing disclosure. Tooltip: id, this Mac, memory free, slots, every permission mode and policy warning. Right-click and drag/drop host actions remain unchanged.

Each orchestrator is followed by its children, then independent lanes/agents. Flat native list rows use one explicit 16 pt child indentation and trailing disclosure buttons; ←/→ still expand and collapse, including returning from a child to its parent. Every unit uses the same status dot and count/duration column. Arriving moves use the same dot family. Other Terminals is a quiet disclosure with count, without a dashed rectangle.

### 6.5 Unit row

One line: the status mark (§3.9) as the row's icon, the name (`.primary`, `.secondary` while the host is stale, 55 % while moving or dragged), and on the right either an orange count of what it waits on you for (its open decisions plus a blocking dialog) or its age in `.secondary` monospaced digits; ⌘ held shows ⌘1–⌘9 there instead. Reason, last message, runtime · model · effort · context and every chip (framework, permission mismatch, pending model change, model warning, move, arrival) live in the tooltip and the Details popover (⌘I, the toolbar's ⓘ): activity and meaning, specs, a context meter, the session id (Copy), started, folder and the chips.

Context menu: Open Terminal ⌘O · Open Shell · Send Message… ⌘⏎ · Details ⌘I · Model & Context… ⌥⌘, · Refresh Context ⌥⌘R · Auto Nudges ✓ ⌥⌘A · ─ · Restart ⌃⌘R · Rename… ⇧⌘R · Move To › · Move Details · Copy Name · ─ · Host Permissions… ⌥⌘P · ─ · Stop ⌃⌘. · Close to History ⌘⌫. Stop and Close act immediately and show Restart / Bring back ⌘Z in a 30-second toast (§3.1); ⌘. only cancels (§8.4).

### 6.6 Other terminals and history

Pane rows (under "Other Terminals"): mark, title and quiet 11 pt activity text (Idle shell, Running agent, Waiting for input); command, folder and `last_line` stay in help. One click activates the pane explicitly; native List selection and per-host keyboard order remain intact. Pane targets always show Terminal and have no Chat toggle. Feed refreshes preserve their selection. Menu: Attach · Adopt · Adopt as Orchestrator… · Move To › · Details; disabled items carry `adoptable.reason`. **History** is a page: a `Table` of closed units on every host, newest first — Name (✓ or a red ✗ for a failed exit; the last line as tooltip) · Host · Closed · Actions (Resume, disabled when not resumable; Forget, a second press confirms). Double-click resumes. Empty: "No History".

### 6.7 Empty states

Per §6.2: one compact group centered horizontally and vertically in the available detail area: one short line above centered relevant actions. This applies to Needs You, Moves, History, an empty session list, no selection and empty search/filter results. Preserve existing typography and button styles, wrap text and stack actions at compact widths; the sidebar still lists every host (without "No units" rows when all are empty).

### 6.8 Sheets

All use `ASheet`. Footer buttons show key caps. ⌘R re-runs any sheet's check.

- **New session** uses no sheet. New and ⌘N open one draft and focus its native composer, with “What shall we work on?”, a placement caption and kind/runtime/host/folder/model chips. Chips edit the draft before any process exists; keyboard cycling and searchable palette values expose the same choices. First Send starts with those choices and retains an optimistic user bubble until native history arrives. Start in Terminal is explicit and preserves typed text in Chat. Every kind uses this composer. Lane also retains inline framework role/reference and a separate Start lane action. Failures retain text, message, hint, copyable command and recovery controls within the detail viewport. Paperclip is disabled until creation. See app.md §12 for defaults and submission locking.
- **Project folder** opens from the folder chip, naming the selected machine. Keep Current folder visible above a bounded 200 pt scroll area for registered projects, that machine's recent folders and discovered directories. Use shared choice-row chrome with 32 pt minimum rows, trailing disclosure, project and link markers, middle truncation and full-path help. Home, Up, Refresh and optional path entry use shared buttons and fields. Only the local host offers Choose on This Mac. Use this folder applies the canonical host path to the draft. Loading, empty, missing and unreachable states remain inline; errors keep a recovery hint and copyable command. Increased Contrast outlines use the existing choice and field tokens. No folder selection sends text or starts a session.
- **Add machine** (`default`, ⌥⇧⌘N): title "Add a machine". Set up with an agent, one plain explanatory line, shared Claude Code / Codex pills, optional "Which machine?" field ("Name or IP address · optional"). One primary Start setup action. Secondary Copy setup prompt plus a caption explaining where to paste it. Connect manually is a quiet disclosure containing the existing SSH form, label and permission controls; its expanded state changes the primary to Add machine. Busy and failures stay inline. Success keeps a Machine health checklist with every pass/warning/failure, row remedies and Recheck ⌘R / Done. The proposal card uses shared InboxCard and AChoiceRow in Needs You and Chat, shows every connection/runtime check and explains that approval installs Airship with Asks first. All colors and boundaries use existing tokens in every theme and Increase Contrast.
- **Permissions** (`default`, ⌥⌘P or the permission pill): title "Permissions · Studio", no subtitle. Three radio rows (36 h; 14 pt radio glyph; label `bodyMedium`; one `small` `text2` clause; an `Info` holding "What can go wrong" and the exact runtime flags in `monoCaption`): "Asks first — Agents ask before running tools" · "Auto-review — The runtime approves routine actions, asks about risky ones" · "Full Access — Any command, no sandbox, no questions" (`warnFg`). Then "Affects" `small` `text2` ("planner, build-auth" or "No running units"); "Apply" `APopup` (At next idle / At next restart / Now ⓘ "Interrupts the current turn"); "Type `studio` to confirm" `mono` field only when loosening. Footer: left `link` "Undo · Asks first" with `caption` "changed 3m ago by you" (within 24 h); Cancel; `primary` "Use Auto-review" / `destructiveFilled` "Turn on Full Access" ⌘⏎, disabled until the dry run for the current choice has returned (arc while pending) and disabled with the reason "Already Asks first" while the chosen mode is the host's current one (⌘⏎ is never a no-op save). Toast: "Studio · Full Access · 3 restart at next idle" with "Undo ⌘Z" for 30 s.
- **Model & context** (`narrow`, ⌥⌘,; the same content as a 320 pt popover from session chips): title "Model & context", no subtitle. Model `APopup` (grouped per `app.md` §8.1; Codex: `quiet` `sm` "Show hidden"; Claude: last item "Add model id…" turns the popup into a `mono` field); Effort `ASegmented` ("Default" + efforts; `APopup` above 4); Context `mono` field "70 % · 700K" with `caption` `text2` "Window 1M · assumed" and `link` "Set window…" when assumed; Codex: `caption` "Codex compacts on its own (≈ 450K)". One `caption` `text2` line "Applies at next idle" with an `APopup` (idle / restart / now) and an `Info` ("Restarts on the same conversation · context applies now for Claude, at restart for Codex"). Footer Cancel · Apply ⌘⏎ (disabled until something changed).
- **Move** (`wide`, ⇧⌘M or drop): title "Move build-auth → Box A", route in the title; folder in the labeled body. Rows: When `ASegmented` "At next idle" / "Now" + `Info` ("Now interrupts and re-runs the current turn"); Permissions on box-a: `PermissionMark` + label (click opens Permissions nested; the check re-runs on close) and, when source ≠ destination, one `warnSoft` line "Ran with Full Access on studio · will ask on box-a" + `Info`. Three blocks whose labels are `ABlockLabel`s, the same `captionMedium` `text2` style as the field labels above them (one label style per sheet; `micro` stays with list group headers): Carries "2 commits · 1 staged · 3 unstaged · 1 untracked · 1 ignored · 1.8 MB" + ignored examples as `mono` chips; Leaves rows "node_modules · rebuilt" with `ACheck` "Leave behind" for leavable fails; Plan `caption` chips "resume · example repository · 0.0 MB · installs: package install · stops: dev server" (`warnFg` for stops). Then Checks: `CheckList`. Loading: `LoadingBlock`, inline "Checking…", primary in loading state. Footer: Cancel · `quiet` "Check again ⌘R" · `primary` "Move" / "Move after it finishes" ⌘⏎.
- **Send** (`narrow`, ⌘⏎): title "Send to planner", `ATextArea` (⌘⏎ sends, ⏎ newline), Cancel · Send. `not_ready` → `ErrorBlock` with `secondary` "Send when ready".
- **Rename** (`narrow`, ⇧⌘R): title "Rename planner", field prefilled, focused and selected so typing replaces it, Cancel · Rename ⌘⏎ (disabled with "Same name" while the field still holds the current name: ⌘⏎ is never a no-op).
- **Adopt as orchestrator** (`narrow`, ⇧⌘⏎): one `small` line "Restarts this agent inside Airship at its next idle" + `Info` ("Same conversation · anything typed but not sent stays put"), Name field, permission line, Cancel · "Adopt at idle" ⌘⏎.
- **Evacuate** (`default`, ⌥⌘E): title "Evacuate Studio", `ASwitch` "Include orchestrators", When `ASegmented`, plan rows "planner → box-a" / "build-auth · stays: no capacity" (`caption` `warnFg`), `caption` `text2` "Takes a few minutes · needs this Mac awake", Cancel · "Evacuate 3 units" ⌘⏎.
- **Remove host** (`narrow`): title "Remove Box A?", line "Stops showing box-a · units keep running", Cancel · `destructiveFilled` "Remove" ⌘⏎.
- **Bring back** (`narrow`): title "Bring back on studio?", line "Only if box-b is off or gone" + `Info` ("If box-b returns with a running copy you will be asked which to keep"), Cancel · `destructiveFilled` "box-b is down — bring back".
- **Move details** (`wide`): title "Move", `mono` id. Phase stepper: nine 16 pt rings joined by 1 pt lines (done `okDot`, current `accent` + arc, failed `badDot`), timings `caption` beneath; Events `mono` `caption` list; Recovery: per command a `caption` label with "Copy ⇧⌘C" on the right and the command in a full-width `MonoBlock` wrapping to three lines, never middle-truncated (a destructive command shows every flag before it is copied). Footer Close.
- **Checks** (`default`): "Doctor · Studio" / "Framework" — `CheckList`; no subtitle; results are in the body; footer `quiet` "Copy report ⌥⇧⌘C" (⇧⌘C stays with the rows' Copy fix) · Done.
- **Keyboard** (`wide`, ⌘/): title "Keyboard shortcuts", `AField` filter focused on open; two columns of small groups (General · Navigate · Create · Unit · Host · Panes, history, moves · Needs you · Terminal · Sheets · Palette · Settings · System) as 28 h rows (action `small` left, `KeyCap`s right), split whole at the group boundary that makes the taller column shortest, so a header never parts from its rows; labels are one verb ("Dismiss", "Open", "Option 1–9"); then STATUS, the legend from `StatusMark`. Footer Done ⎋.

### 6.9 Banners and toasts

Evacuate offer: `ABanner(warn)` above Needs-you: "Evacuate this Mac?" `small` with its `Info` on that line · reason `caption` beneath · `sm` `quiet` "Plan ⌥⌘E" · `sm` `quiet` "Snooze 30m ⌥⇧⌘E" (the router carries the chord while the banner shows; the palette lists "Snooze evacuate offer") · `close` ("Dismiss  esc": ⎋ reaches the banner once no toast, filter or selection claims it); "Moves take a few minutes and need it awake" is the `Info`. The Evacuate sheet loads its dry-run plan through `cli.run`, so nothing toasts behind it. Toasts per §3.14; the Dock badge is open decisions + blocked units, "!" when a host is unhealthy; notifications unchanged in policy with titles shortened to "<unit> · <host>".

### 6.10 Settings window (⌘,)

720 wide, 480–800 tall (the rail and the pane's scroll view take the window's height). Left rail 180 pt, `sidebar`: General ⌘1 · Appearance ⌘2 · Defaults ⌘3 · Hosts ⌘4 · Providers ⌘5 · About ⌘6 as 32 h rows (selected neutral `active` pill). Right: `canvas`, 24 pt padding, pane title `title`, hairline, then rows: label column 160 pt `small` `text2` leading-aligned, control column fills and never widens the pane (previews assert it); an `Info` after any label that needs explanation. Host › Defaults… opens this window on Defaults; there is no host-defaults sheet.

- **General**: CLI — `mono` path + version, `sm` `secondary` "Reinstall" (`Info` "Airship bundles its own copy of the CLI and installs it to ~/.airship/bin"); "Advanced ›" disclosure with the path override field. "Open at login" `ASwitch`. "Hold ⌘Q to quit" `ASwitch` + `Info` (on by default, §3.19). "Host tmux from Airship" `ASwitch` + `Info` ("Stops repeated macOS privacy prompts by making Airship the process that owns the tmux server") + `caption` status "hosted by app" / "switches when the server next starts". Notifications: state `caption` + `sm` `secondary` "Enable" / "Open System Settings". "Files written outside ~/.airship" disclosure with `mono` paths.
- **Appearance**: every row `stacked` (label above its control at the pane's left edge; one pane never mixes a stacked row with the label column), 20 pt apart. `ThemePicker`: three columns of preview cards, each showing sidebar, card and terminal colours. Clicking applies and persists immediately. Airship Dark is selected on first launch; Sync with OS is off until enabled and selects independent light/dark presets; existing ⌃⌘1–3 Appearance shortcuts select the matching pair. App icon picker (§4.4), the well spanning the pane, with one `Info` on the label ("Dock, ⌘-Tab and window icon while Airship runs. Finder and Launchpad keep the default…"). App zoom stepper 80–140% (same level as ⌘+/−/0). "Reduce Motion" row showing "On · from System" / "Off · from System" with an `Info`.
- **Hosts**: a table: Host · SSH · Permissions · Status · Version, 32 h rows with hairlines; hover reveals `more` (Permissions…, Update, Doctor, ─, Remove…). Status cell: dot + "reporting" `okFg` / "stale" `warnFg` / "unreachable" `badFg`. `md` `secondary` "Add…" beneath.
- **Defaults**: one runtime chooser, then one compact row per runtime, with model and effort aligned in a shared trailing column. Empty controls read Default model and Default effort (Inherit model / Inherit effort inside an override scope); no role grid appears in the visible area. One Overrides & framework disclosure contains scope, role, override model/effort, context and the framework selector/settings/validation. Values save through the CLI. Context and window details belong behind the disclosure or in the session's model popover. Defaults affect new sessions.
- **About**: the stacked `BrandLockup` (§4.2), "Airship 1.0.0 · CLI 1.0.0", "Built by Marker.", `link`s "Licenses" and "Third-party notices" opening a `wide` sheet in `monoCaption`.

### 6.11 Menu bar

- **Airship**: About · Settings… ⌘, · Services · Hide ⌘H · Hide Others ⌥⌘H · Quit ⌘Q (the key is held to quit, §3.19; a click quits at once).
- **File**: New Agent ⌥⌘N · New Orchestrator ⇧⌘N · New Lane ⌃⌘N · ─ · Add Machine… ⌥⇧⌘N · ─ · Close ⌘W · Close Window ⇧⌘W.
- **Edit**: standard, with one Undo item ⌘Z: it reads the visible toast action (Undo, Restart or Bring back) and undoes it for 30 s. Stop/Close toast undo takes priority over focused editors; permission undo yields to fields. Without a toast it is plain "Undo" (the field's own); Redo ⇧⌘Z; Copy Command ⇧⌘C.
- **Unit**: Open Terminal ⌘O (⏎ in the list) · Open Shell · Send Message… ⌘⏎ · Details ⌘I (Space in the list) · Model & Context… ⌥⌘, · Refresh Context ⌥⌘R · Auto Nudges ⌥⌘A (check mark when on) · Restart ⌃⌘R · Rename… ⇧⌘R · Move… ⇧⌘M · Move To › · Copy Name ⌘C · ─ · Stop ⌃⌘. · Close to History ⌘⌫. Open Terminal and Details carry a `menuChord` (the ⌘ equivalent the menu bar binds while the list keeps ⏎ and Space); Copy Name is router-scoped (Edit › Copy owns ⌘C in the menu bar), so it is the one item without a key equivalent.
- **Host**: Permissions… ⌥⌘P · Defaults… ⌥⇧⌘, · Doctor ⇧⌘D · Reap Finished Lanes ⌥⌘⌫ · ─ · Evacuate… ⌥⌘E · Remove….
- **Needs You**: Accept ⌘⏎ (router-scoped: Send Message owns the menu equivalent) · Accept All ⇧⌘A · Next ⌥⌘J · Previous ⌥⇧⌘J.
- **Go**: Search ⌘K · Filter ⌘F · Focus List ⌥⌘← · Focus Terminal ⌥⌘→ · Next Unit ⌥⌘↓ · Previous Unit ⌥⌘↑ · Unit 1–9 ⌘1–9 · Host 1–7 ⌥⌘1–7.
- **View**: Show/Hide Sidebar ⌃⌘S (`SidebarCommands`) · Appearance › System ⌃⌘1 / Light ⌃⌘2 / Dark ⌃⌘3 · Show Terminal ⌃⌘T · Show Explorer ⇧⌘E · Reconnect ⌘R · Zoom In ⌘+ or ⌘= · Zoom Out ⌘− · Actual Size ⌘0 · ─ · Enter Full Screen ⌃⌘F.
- **Window**: Minimize ⌘M · Zoom · ─ · Settings… ⌘, (standard list).
- **Help**: Keyboard Shortcuts ⌘/ · Take the Tour ⌘T · Airship Help (airship.party/docs).

Unit, Host and Needs You menus act on the selected row (or the open terminal's unit) and are disabled otherwise.

---

## 7. Onboarding

Goal: downloaded DMG → first running agent in three clicks when Python and a logged-in runtime are present; every missing piece is one click or one copyable command away; nothing explained twice.

### 7.1 Rules

- One screen, not five. The five first-run states of `app.md` §4 become one Setup screen with a live checklist. The user never sees a sequence of distinct screens.
- The app bundles `airship`, `SHA256SUMS` and `install.sh` built from the same commit in `Contents/Resources/cli/` (staged by `build.sh`; release CI builds the native universal executable first; the app's `MIN_CLI` equals the bundled version). "Install" runs `/bin/sh <Resources>/cli/install.sh --from <Resources>/cli --no-init` with `AIRSHIP_CLIENT=app` through `Shell.run` (120 s timeout). The app never writes `~/.airship` itself.
- Detection is read-only and silent: `doctor --json`, `runtimes ls --json`, `version --json`; repeated on "Check again", after each step, when the window regains focus, and every 10 s while a runtime row is pending.
- Permissions are one line with an `Info`; the default is Asks first and is not a choice on this screen.

### 7.2 The screen

Replaces the whole window (no sidebar or toolbar; the title reads "Set Up Airship"); a leading-aligned column, max width 520, 20 pt margins, custom 28 pt buttons (filled primary ⌘⏎, quiet secondary Check Again ⌘R).

```
▬  (mark 24)
Set up this Mac                                  display
Two steps, then your first agent.                small text2

✓  Native CLI                 ~/.airship/bin/airship
○  airship CLI                not installed              [Install]
○  tmux 3.2+                  not found          ⓘ      [Copy fix]
○  Claude Code                installed · sign in      [Sign in]
✓  Codex                      installed · signed in

[ Install and set up                        ⌘⏎ ]  lg primary
[ Check again  ⌘R ]                               md quiet
› Files written outside ~/.airship                caption text3 (after setup)
```

Rows 28 h: `CheckMark` at x = 0 (`✓` ok, `○` `text4` pending, arc while running, `×` fail), name `body`, then three fixed columns so every status shares one right edge regardless of what follows it: the status `monoCaption` `text3` right-aligned (it takes what is left and falls back to its short form), an 18 pt `sm` `Info` slot and a 72 pt action slot, both reserved with a clear placeholder even when empty (a framed `EmptyView` lays out as nothing). Row actions only copy or open something (Copy fix · Copy · Get Python); installing and updating belong to the primary alone, never to a second button on the row.

1. **Python 3.12+** — the installer's probe order, run by the app. Fail: "not found", `sm` `secondary` "Get Python" opening python.org/downloads, `Info` with `brew install python@3.12` and "Airship is a stdlib Python zipapp; the installer pins the interpreter it finds". The primary is disabled until this passes; its tooltip says why.
2. **airship CLI** — present and `version --json` schema ok. "0.9.2 · needs 1.0" when the bundle is newer; the primary reads "Update and set up" (same installer over it).
3. **tmux 3.2+** — from doctor; fail shows the check's remedy in the `Info` and "Copy fix"; the primary is disabled and says why inline beneath it ("Install tmux first") next to a `link` "Open Terminal", so the copied command has somewhere to go. The Python row's failure shows the same inline reason and link.
4. **Claude Code** / 5. **Codex** — from `runtimes ls` (`installed`, `logged_in`, `remedy`): "installed · signed in" (`✓`); "installed · sign in" (`○`, `sm` "Sign in" starts the native CLI flow; show its browser URL, Copy code, optional browser return-code field, Cancel and completion inline); "not detected" (`○`, `Info` with the install command from `remedy`). Neither is required: with one installed the primary stays enabled; with none it reads "Set up anyway" and the empty state still offers the in-app tour.

The primary does everything still needed, in order: install CLI → `init` → `server rehost app` (on by default; the toggle lives in Settings → General) → re-check → dismiss. While running the button shows the arc and rows flip `○ → arc → ✓` live. Failure stops at the failing row with an `ErrorBlock` beneath it (installer's last stderr line, "Copy log", "Try again"; tailored hints for Python, permission denied on `~/.airship`, and quarantine on the pyz with the `xattr` command). "Check again" is always available; `init` is idempotent.

After setup the screen becomes the normal list with the "Nothing running" `EmptyBlock` (§6.7): **New** opens a local orchestrator draft with editable chips and focuses the native composer. No creation form is required.

### 7.3 Degraded and returning paths

- CLI too old: the primary becomes "Update and set up"; init done but tmux missing: only row 3 fails, the primary is disabled with "Install tmux first" inline (and as its tooltip) plus "Open Terminal".
- No runtime: setup completes; the empty state offers "New agent" and the in-app "Take the tour".
- Notifications are not requested here; the first Needs-you event that would notify triggers the system prompt.
- Returning user, nothing wrong: the screen never appears. A regression (CLI removed, tmux gone) brings it back with only the failing rows expanded and passing rows collapsed into one more row: a pass `CheckMark` in the mark column and "4 checks passed" `small` `okFg` at the text edge.
- Feed never arrives after setup: the list shows `LoadingBlock` sections and the header's warn dot; after 20 s an `ABanner(warn)` "Status isn't arriving" with `quiet` "Run doctor".
- `AIRSHIP_SETUP=<row>` previews the screen with that row failing (replaces `AIRSHIP_FIRSTRUN`).

---

## 8. Keyboard

### 8.1 Rules

1. Every app shortcut carries ⌘. Nothing is ever taken from the agent: every non-⌘ key (⎋, ⌃C, ⌃R, ⌃L, ⇧⏎ as ESC-CR) reaches tmux untouched while the terminal is focused.
2. Keys that macOS or text editing own are never bound (§8.4).
3. "Current unit" = the selected row, else the open terminal's unit; with neither, unit actions are disabled and menus show them dimmed.
4. While a text field or area is first responder, only the **global** table routes; everything else goes to the field. ⌘., ⌘⌫, ⌘⏎, ⌘C, ⌘↑↓ and digits are therefore list-only.
5. In a sheet, ⎋ and ⌘. cancel, ⏎ runs the primary (⌘⏎ when a text area is focused); list shortcuts are suspended.
6. One table in `KeyRouter` drives the menu bar, the context menus, the palette's key caps, every tooltip and the ⌘/ sheet. Tests assert no two actions share a key within a scope, no menu equivalent repeats (including the ones AppKit adds), no key is in the reserved set, and every action has a key except Remove host; `AIRSHIP_DUMP_MENU=1` prints the live menu bar and exits non-zero on a duplicate.
7. The router moves the selection (↑ ↓ ⌘↑ ⌘↓) whether or not a row has focus; a focused row owns its action keys (⏎, Space, ⌘…), so nothing fires twice.
8. ⌘ held for 300 ms shows `⌘1`–`⌘9` caps on the first nine units in visual order.

### 8.2 Global

| Keys | Action |
|---|---|
| ⌘K | Command palette (also from the terminal) |
| ⌘/ | Keyboard shortcuts |
| ⌘, | Settings: opens or fronts the Settings window from anywhere, the terminal included |
| ⌘N | Open a new session draft and focus its composer |
| ⇧⌘N / ⌃⌘N / ⌥⌘N | New orchestrator / lane / agent |
| ⌥⇧⌘N | Add machine… |
| ⌘F | Filter the list (field slides in under the header; ⎋ clears) |
| ⌘R | Reconnect terminal; refresh the status feed; re-run a sheet's check |
| ⌘W | Close the terminal pane; with none open, close the window |
| ⇧⌘W | Close the window |
| ⌃⌘T | Show / hide the terminal pane (reopens the last unit) |
| ⇧⌘J | Switch Chat / Terminal for the open unit |
| ⇧⌘L | Focus composer (switches from Terminal to Chat) |
| ⌥⇧⌘↓ / ⌥⇧⌘↑ | Jump to latest / page earlier chat history |
| ⌃⌘L | Expand / collapse selected tool (last loaded tool before selection) |
| ⌃⇧⌘C | Copy last loaded assistant reply |
| ⇧⌘] / ⇧⌘[ | Next / previous editable session-chip chooser |
| ⇧⌘E | Show / hide the Explorer (while a terminal is open; ⌘E is Use Selection for Find) |
| ⌥⌘← / ⌥⌘→ | Focus the list / the terminal |
| ⌘1–⌘9 | Open unit n's terminal |
| ⌥⌘1–⌥⌘7 | Jump to host section n (⌥⌘8 is Zoom) |
| ⌥⌘↑ / ⌥⌘↓ | Previous / next unit (opens its terminal when one is open) |
| ⌥⌘J / ⌥⇧⌘J | Next / previous Needs-you item |
| ⇧⌘A | Accept all recommendations (two-step) |
| ⌘Z | Undo the visible toast action (permission change, Stop or Close; 30 s; Stop/Close toast takes priority over editor undo) |
| ⇧⌘C | Copy the command offered by a toast, error block or check row |
| ⌘+ or ⌘= / ⌘− / ⌘0 | Whole-app zoom in / out / actual size (all focus contexts) |
| ⌘T | Take the tour (Help menu; the empty state's button and the palette carry it; the app has no tabs) |
| ⌃⌘1 / ⌃⌘2 / ⌃⌘3 | Appearance System / Light / Dark (View › Appearance) |
| ⌥⇧⌘E | Snooze the evacuate offer for 30 minutes (while its banner shows; no menu item, the router and the palette carry it) |
| ⎋ · ⌘. | Dismiss toast, popover or filter; disarm a confirm; clear selection; dismiss the evacuate banner (in that order). ⌘. is macOS's Cancel and only ever cancels here |
| ⌃⌘F · ⌘M · ⌘H | Full screen · minimize · hide (system) |
| ⌘Q | Quit: hold for 1 s; a tap shows the Quit HUD (§3.19). Seen first by `KeyRouter`, before any window, sheet or terminal |

### 8.3 Scoped

**List focused** (row, card, header or disclosure selected)

| Keys | Action |
|---|---|
| ↑ ↓ · ⌘↑ ⌘↓ | Move selection · first / last |
| ← → | Collapse / expand the focused disclosure, or the Context of the focused decision card (the ⌘/ reference lists it under Navigate as "Collapse / expand") |
| ⏎ | Open terminal (unit, pane) · resume (history) · expand (compact Needs-you row) · Terminal (dialog) · primary action (move row: Retry / Finish); Unit › Open Terminal binds ⌘O in the menu bar |
| Space · ⌘I | Details popover (unit, pane, move); Unit › Details binds ⌘I in the menu bar |
| ⌥⌘B · ⇧⌘M | Move row: Bring back… (frozen) · Another host… (rolled back; the move chord) |
| ⌘⏎ | Send message… (unit) · Accept / Queue (decision) · first option (dialog) · Adopt (pane) |
| ⇧⌘⏎ | Adopt as orchestrator… (pane) |
| 1–9 | Choose visible alternative n on the focused decision card (recommendation is ⌘⏎), or option n on the focused dialog card |
| ⌥⌘, | Model & context… |
| ⌥⌘R | Refresh context |
| ⌥⌘A | Auto nudges on / off |
| ⌃⌘R | Restart |
| ⇧⌘R | Rename… |
| ⇧⌘M | Move to… (host picker; ⏎ opens the move sheet) |
| ⌘C | Copy the row's name (`host:unit`) |
| ⌃⌘. | Stop immediately (list or Chat; Restart ⌘Z toast) |
| ⌘⌫ | Close to History immediately (unit; Bring back ⌘Z toast) · Forget (history; inline confirm) |
| ⌥⌘P | Permissions… (selected host, or the current unit's host) |
| ⌥⇧⌘, | Defaults… (host) |
| ⇧⌘D | Doctor (host) |
| ⌥⌘⌫ | Reap finished lanes (host) |
| ⌥⌘E | Evacuate… (host) |

Remove host and Forget-all have no key by design; they are in menus and the palette.

**Chat focused**: Return in the composer or ⌘Return sends; ⇧Return inserts a newline. IME composition completes before submission. Approval digits 1–9 belong to the visible card only outside fields. Space activates the focused tool header. Conversation commands are in Go, View and Edit plus the palette and tooltips. The ⌘/ sheet groups them under Conversation.

**Explorer focused**: ⌘O or Return opens the selected file/folder; ⌘Return inserts its path; ⌘C copies the path; ⇧⌘R reveals it in Finder; ⇧⌘. toggles hidden files; ⌃⌘O reveals the unit folder. Context menus/options carry catalog caps or help. Explorer keeps native list selection and disclosure; list-unit commands do not route into it.

**Terminal focused**: ⌘C / ⌘V copy (OSC 52 for remote) / paste stay with Ghostty. ⌘+ / ⌘= / ⌘− / ⌘0 change the shared app zoom once, including the terminal font. `Shortcuts.terminalAppActions` explicitly allows app navigation: search, Settings, new, close, reconnect, mode/Explorer toggles, focus, unit/host navigation, tour, appearance and zoom. All other keys pass to the runtime, including ⌘., digits, Esc, Control C/R, Stop and chat tool/history/chip keys. List/Needs You menu equivalents are disabled while Terminal owns focus.

**Sheets, palette, Settings**

| Keys | Action |
|---|---|
| ⎋ / ⌘. | Cancel; close the palette |
| ⏎ / ⌘⏎ | Primary (⌘⏎ when a text area is focused) |
| ⌘1–⌘4 | Segment in the owning sheet (New: type; Move: when; Appearance: theme); the range is the segment limit |
| ⌘1–⌘5 | Settings panes (Settings window only) |
| Tab / ⇧Tab | Field order |
| ← → · 1–4 | Segmented control when focused |
| ← → · Space | Icon picker move / apply |
| ↑ ↓ · ⌘↑ ⌘↓ · ⏎ · ⌘⏎ | Palette move · jump · run · run and keep open |
| ⌘R | Check again (Move, Add machine, Setup) |
| ⌥⇧⌘C | Copy report (Doctor sheet; ⇧⌘C stays with a row's Copy fix) |

### 8.4 Conflict audit

Reserved and never bound:

- **System**: ⌘. (Cancel in every dialog, Terminal's interrupt, Xcode's stop: in Airship it only ever cancels, like ⎋), ⌘Space, ⌥⌘Space, ⌘Tab, ⌘`, ⌃↑ ⌃↓ ⌃← ⌃→, ⌃⌘F, ⌃⌘Q, ⌃⌘D, ⌃⌘Space, ⌥⌘Esc, ⌥⌘D (Dock), ⌥⌘H, ⌥⌘M (Minimize All), ⌥⌘T (Show/Hide Toolbar), ⌘H, ⌘M, ⌘Q, ⇧⌘Q, ⇧⌘3/4/5/6, ⇧⌘/ (Help search), ⌥⌘8 (Zoom), ⌥⌘I (Inspector in some setups), fn/globe, F-keys.
- **Text editing** (kept by fields except visible Stop/Close toast ⌘Z recovery): ⌘←→↑↓, ⌥←→, ⌥↑↓ (paragraph), ⌥⌫, ⌘⌫, ⌃A/E/K/N/P/B/F/D/H/T/O/Y/L/V, ⌘A/Z/⇧Z/X/C/V, ⌥⌘C/V (Copy/Paste Style), ⌥⇧⌘V (Paste and Match Style), ⌘E, ⌘G, ⌘J (Jump to Selection), ⌘; ⇧⌘: (Spelling), ⇧⌘T (Fonts), ⌘B/U (Bold/Underline, kept reserved although the app has no rich text). ⌘I is not reserved: with no Format menu or rich-text view there is no Italic to lose, and it is the conventional Get Info key, so Unit › Details binds it (§6.11).
- **Terminal**: every non-⌘ key; ⌘K is taken for the palette (`⌃L` clears; there is no "clear" to lose).
- **App conventions left free**: ⌘S, ⌘P, ⌘D, ⌘L. ⌘O is Open Terminal (the menu equivalent of ⏎) and ⌘T is Take the Tour: both keep their conventional sense (open, and a "new" thing in an app without tabs).

Resolutions:

| Candidate | Problem | Decision |
|---|---|---|
| ⌃1–9 (unit n) | optional "Switch to Desktop n"; Emacs-style ⌃ keys in fields; tmux prefix setups | ⌘1–9 |
| ⌥↑↓ (next/previous unit) | paragraph movement in fields | ⌥⌘↑↓ |
| ⌃⇧↑↓ (agents only) | adjacent to Mission Control; rarely used | dropped; ⌘F filter and the palette cover it |
| ⌥⌘M (host models) | Minimize All | ⌥⇧⌘, (⇧ widens ⌥⌘, from unit to host) |
| ⌥⌘D (doctor) | Dock | ⇧⌘D |
| ⌥⌘C (copy command) | Copy Style in text views | ⇧⌘C (Colors matters only in rich-text views, which the app has none of) |
| ⌥⌘T (show terminal) | Show/Hide Toolbar | ⌃⌘T |
| ⌘J / ⇧⌘J (next / previous decision) | Jump to Selection | ⌥⌘J / ⌥⇧⌘J |
| ⌘⏎ (Accept) vs ⌘⏎ (Send Message) | duplicate menu equivalent | Accept is router-scoped (the card and the ⌘/ sheet show ⌘⏎); Send Message keeps the menu key |
| ⌘C (Copy Name) | Edit › Copy already binds ⌘C; AppKit drops the second cap | router-scoped, list-only |
| ⌘. (stop) | "Cancel" in dialogs and the Terminal.app interrupt: a user mashing ⌘. at an agent would arm and fire Stop | ⌃⌘. for Stop; ⌘. reserved and routed only as ⎋ (sheets, palette, toasts, confirms, selection); never routed while the terminal is first responder |
| Space · ⏎ (Details · Open Terminal) | no menu-bar equivalent possible for a bare key | `menuChord` ⌘I · ⌘O bound by the menu bar; the list keeps Space and ⏎ |
| ⇧⌘C (Copy report) | the Doctor sheet's rows already bind ⇧⌘C for Copy fix | ⌥⇧⌘C |
| ⌥⌘T (Take the tour) | Show/Hide Toolbar | ⌘T (no tabs to open) |
| ⌘⌫ (close to history) | delete-to-line-start in fields | kept: list-only |
| ⌘0 | terminal reset vs app zoom | one app-wide Actual Size action; Ghostty zoom defaults unbound |
| ⌘1–9 vs ⌘1–6 in Settings | different windows | no overlap; Settings owns them only while key |
| ⌘Z | text undo | one Edit › Undo item: the field wins while focused; otherwise it undoes the visible toast action; a Stop/Close toast takes priority over editor undo while visible |
| ⌘F, ⌘W, ⌘R | standard find / close / reload | contextual Chat find/sidebar filter; Terminal owns find |
| ⌘G / ⇧⌘G | native field Find Next / Previous | Conversation find only while its field or history owns focus; composer retains editing |
| ⇧⌘F | search across conversations | global; distinct from Terminal’s ⌘F |

---

## 9. States catalogue

| Surface | Empty | Loading | Error | Stale |
|---|---|---|---|---|
| List | `EmptyBlock` after hosts (§6.7) | `LoadingBlock` after 300 ms on first frame | feed down: header dot, rows keep last state | rows `text3`, chips and meters at 60 %, marks dashed |
| Needs you | section hidden | — | — | cards keep; moving dims to 70 % |
| Host section | "No units" row | `LoadingBlock` until first frame (new host) | `host_error`: dashed dot + reason line | "not reporting · Ns" |
| Terminal | "Attach ended" banner | `sidebar` only | "Attach failed" banner with hint + Copy | — |
| Palette | "No matches" | three skeleton rows | — | — |
| Sheet body | per sheet | `LoadingBlock` + loading primary | `ErrorBlock` above the footer | — |
| Settings → Hosts | "No machines · Add…" | skeleton rows | `ErrorBlock` | status cell |
| Settings → Defaults | "Roster unavailable" + Retry | skeleton cells | inline `warnFg` | "updates when reachable" |
| CheckList | "All N checks passed" | — | — | — |
| Setup | — | arc on the running row | `ErrorBlock` under the failing row | — |

---

## 10. Implementation notes and tests

- Files: `DesignSystem/` (§3, including `AppIconManager.swift` and `AppIconPicker.swift`), `Icon/Mark.swift` (symlinked as `DesignSystem/BrandMark.swift`), `Icon/render.swift`, `Resources/AppIcons/`, `brand/`, `Resources/cli/{airship,SHA256SUMS,install.sh}` staged by `build.sh` from `dist/`, `Setup.swift` (replaces `Onboarding.swift`), a `Settings` scene with `AppearancePane`.
- Appearance: legacy `appearance` ∈ {system, light, dark} is retained. `theme` stores a preset id or `sync`, defaulting to `airship-dark`; existing theme/appearance preferences are preserved; `lightTheme` / `darkTheme` store the OS pair. An explicit theme determines native window appearance. `AIRSHIP_THEME` overrides the preset in previews; `AIRSHIP_APPEARANCE` chooses the appearance when synced. Live terminal changes call `setTheme` on the existing Ghostty controller.
- Selection model: one `PanelSelection` owned by `ShellState.shared.panel`; `ShellState.selection: RowID?` is a view of it (`RowID.key` round-trips: units, panes, history, decisions, hosts and the sidebar pages). The sidebar's `List(selection:)` shows what the detail shows (`ShellState.shownKey`) and selecting a row calls `ShellState.activate`, which drives the detail (a unit or pane opens its terminal, a page shows it). `KeyRouter` routes ↑↓ ⌘↑ ⌘↓ through `PanelSelection.order` (unit and pane rows in visual order) unless the sidebar's outline view is first responder, which moves its own selection; it checks `window.firstResponder` before routing action keys, so the terminal and text fields never see list keys. Previews: `main-selected` plays ↓ ↓ through the router and must differ from `main`.
- `Shortcuts.swift` holds the single action catalog; `KeyRouter` handles focus routing; menus, context menus, palette caps, tooltips and the ⌘/ sheet are generated from it.
- Identifiers: bundle id `party.airship.app`; every reverse-DNS label derives from it (`party.airship.app.tmux`).
- Previews: `AIRSHIP_SETUP=<row>`, `AIRSHIP_ICON=<id>`, `AIRSHIP_APPEARANCE`, `AIRSHIP_WIDTH`.
- Tests: `PaletteTests` asserts every pair in §2.1; `DesignSystemTests.testShellUsesNativeChrome` asserts the window is a `NavigationSplitView` with `SidebarCommands` and the sidebar filter, keeps its title bar, the sidebar is a `.sidebar` `List(selection:)`, and nothing uses `.alert(`; `ShellShortcutTests` asserts the table has no duplicate keys per scope, no duplicate menu equivalents, none from §8.4, the audit's resolutions and a key for every action; `Tests/test_menu.py` runs `AIRSHIP_DUMP_MENU=1` against the built binary; previews fail on `LayoutAssert` violations (a Settings control wider than its column) and when Settings is not 720 wide; an icon test loads all six `Resources/AppIcons/*.icns` and asserts that applying one never touches the bundle (§4.4 explains why Finder keeps the default).
- Acceptance: every screen in §6 and §7 rendered light and dark at 820×540 and 1440×1000 with the synthetic fixtures — native sidebar/toolbar structure and custom controls, one-line sidebar rows, nothing centred but empty states, 16–20 pt margins, no clipped text, no horizontal scroll, no emoji; the fresh-machine run (throwaway `HOME`, Python present) reaches a terminal in three clicks; the icon picker survives relaunch.

---

## 11. Edits to `docs/spec/app.md`

1. §3: text sizes and the borders sentence → §2 and §5 here; minimum sizes per §5.1.
2. §4: the five-state table → the Setup screen (§7); the README install command → the bundled installer; Python and runtime rows added.
3. §6.1: chips cap (one row + "+N"); number overlay on ⌘, not ⌃; context menu with shortcuts. §6.3: compact Needs-you rows and the "Accept" label. §9.4: strip copy per §6.3 here; "Bring back" is a sheet.
4. §7: "lock symbol / shield symbol" → `PermissionMark`; "What can go wrong" and flags → `Info`; the toast gains ⌘Z.
5. §9.2: the Move sheet layout (CARRIES / LEAVES / PLAN).
6. §13: the whole table → §8 here (⌃1–9, ⌥↑↓, ⌃⇧↑↓ removed) and the one-table discoverability rule.
7. §15: Settings is a window with a rail; new Appearance pane; Defaults saves on commit.
8. §16: `build.sh` stages `Resources/cli/`; bundle id default `party.airship.app`; the tmux LaunchAgent label is `party.airship.app.tmux`.
9. §17: replaced by §2.1 and §4 here.
10. §18: `AIRSHIP_SETUP` replaces `AIRSHIP_FIRSTRUN`; add `AIRSHIP_ICON`, `AIRSHIP_WIDTH`.
11. §19: `Palette.swift` → `DesignSystem/Tokens.swift`; list the new files; `Onboarding.swift` → `Setup.swift`; `Icon/mark.svg` deleted, `Icon/Mark.swift` added, `Icon/render.swift` compiled with it.
12. `cli.md`: `airship --version` accepted alongside `version`; `doctor` text output formats values and shows remedies only on non-pass checks. `config.md`: LaunchAgent labels follow the bundle id.
13. `app/AGENTS.md`: the icon paragraph → the Formation mark, `Icon/Mark.swift` and the `render.swift` command; add the no-stock-control rule and the grep test.

## 12. Beta shell and guided tour

The toolbar carries a single title and functional 14 pt regular icons. No subtitles, redundant icon+text labels, decorative empty-state symbols or generic palette info glyphs. Sheets have one title; essential host/unit context belongs in that title or a labeled body row. Needs You cards show the question, one metadata line, actions and a quiet Context disclosure. The recommendation is the primary button; long answers use “Accept recommendation” with the verbatim payload in help. Custom replies open from Reply… instead of a permanent input. Empty states use one short line and actions. Settings has at most one explanatory line per section, and keyboard-focusable rail buttons.

Help › Take the Tour, ⌘T, ⌘K and the empty state launch `GuidedTour`, with six stops: Needs You/sidebar; New; actual ⌘K palette; a unit’s terminal; Details/Explorer; Settings › Appearance. Next / Back / Skip are always available; Esc and ⌘. close, Return/→ advance, ← goes back, Tab reaches the controls. Coach marks are anchored to view geometry across the native toolbar and Settings window. They clamp inside the viewport, use theme tokens, and do not invoke the CLI or attach a terminal. If no terminal is open, a clearly labeled example occupies the actual detail area, with its own terminal and Details/Explorer anchors. No synthetic data is inserted into the live store. Previous palette, Settings tab/window, sidebar visibility and keyboard responder are restored on dismissal. Offer once after setup via a modeless bottom invitation; Later dismisses it, and Help always reopens it.

Settings › General › Run self-test invokes CLI `tour --runtime stub`. It requires two free slots and creates/removes temporary units; the UI says so before running. Running state is inline; each returned step retains its pass/fail, detail and duration, including partial failures. Failure message, hint and copyable command remain visible. Framework data loads only in its own Settings pane, so Appearance and the tour do not issue unrelated CLI reads.

Increase Contrast uses native accessibility Aqua/Dark Aqua in previews (`AIRSHIP_PREVIEW_CONTRAST=high`) and explicit SwiftUI increased contrast. Custom fields, buttons, toggles, selectors, chips and selection have visible boundaries; the shared stroke strengthens to a full point and high-contrast border tokens. Native titlebar safe areas remain intact. Render every window in both appearances and sizes, with Increase Contrast in each of at least five critique/fix rounds. Review contact sheets plus full-size sidebar-top and toolbar crops; keep measurements and the critique log in `ux-audit.md` and the per-symbol inventory in `icon-inventory.md`.


## 13. Native conversation surface

The unit detail defaults to a centered conversation column (720 pt maximum, 28 pt history gutters).
Keep the native split view, sidebar and unified toolbar. Chat / Terminal is a shared pill selector;
⇧⌘J uses the shortcut catalog. Terminal remains edge-to-edge with its existing behavior.

Assistant prose uses 14 pt system text with 5 pt extra line spacing, open neutral canvas and 24 pt event
gaps (6 pt between tools, 8 pt after thinking). Headings use 15/17/21 pt semibold. Compact user bubbles align right with 14 pt continuous corners,
`inset` fill, token boundary and at least 64 pt leading clearance. Thinking is a quiet collapsed disclosure.
Tool rows are 36 pt, use a functional category glyph, 12 pt monospaced title, textual status and disclosure.
Expanded output uses `inset`; unified diff additions use `okFg/okSoft`, removals `badFg/badSoft`.
Code blocks have a quiet language/Copy header and horizontally scrollable 12 pt monospace content.
Notices use caption text between token hairlines. Event text remains selectable and links remain native.

The composer docks below scrolling history with 24 pt gutters, `surface` fill, 16 pt continuous corners,
a strong token boundary and no shadow. The native prompt grows from 60 to 144 pt; Return sends and
Shift Return inserts a newline. Footer chips reuse SessionBar and SessionChip; retain their replacement
and model controls. Working is a static 5 pt accent dot plus caption. Interrupt sits beside Send in the composer; Stop stays in unit controls.
Dialogs sit immediately above the composer using the existing fingerprint-checked inline card.
The question is the title; the context is quiet caption text. Answers use full-width `AChoiceRow`s,
28 pt minimum, 4 pt gaps, `r2` corners, a fixed 16 pt number-key column, and 13 pt labels on one
line when they fit, wrapping to their content height only when needed, with verbatim text in help.
Rows use 8 pt horizontal and 4 pt vertical padding. Cards use 10 pt padding and 6 pt gaps, a 13 pt
question and 11 pt metadata. Terminal-output disclosure and Open Terminal share one 24 pt footer.
No minimum card height, nested answer scroller, blank reserved body or oversized title. The recommended (or first) answer has an accent-soft
fill and accent boundary; negative answers use `badFg`. Open Terminal is a separate 24 pt quiet link.
Decision recommendations and alternatives use the same rows. In a short window, the approval/error
area scrolls independently above the pinned composer; the prompt and its footer never scroll away.
Dialog keys are cataloged in the Dialog choices scope: 1–9 answer, ↑/↓ focus choices, Return confirms,
and Escape returns to the composer (or list in Needs You). Fields, sidebar, sheets and terminals retain
their own keys. No caption or reserved hint row follows the composer; Shift Return is explained only
in the Send tooltip. Tool headers share neutral hover/pressed feedback and a keyboard focus boundary.
Jump to latest is a quiet secondary pill. Motion never shifts streaming text or runs a per-frame timer.

Every custom boundary uses the shared contrast-aware stroke. All ten themes use their existing semantic
tokens; no literal chat colors. Verify chat, expanded edits, dialogs, working, empty and Terminal at both
window sizes and normal/increased contrast. `controls-states` includes mode tabs and the native prompt.


Open Shell is a secondary Unit/context-menu action and searchable palette entry without
a global shortcut. It opens a separate native titled, resizable window with the shared
terminal surface and theme, using the unit host's plain login shell and working directory.
The main window retains Chat and the agent's Terminal attachment, including dialog/sign-in
recovery. Use native window chrome; no additional toolbar or custom window frame.

## 14. Usage

Keep Usage in the sidebar footer with the shared quiet button, monospaced percentage and a
6 pt amber attention dot when a fresh window reaches 90 percent. Its sheet uses `ASheet`,
leading-aligned host/account groups, native linear `ProgressView`s, theme accent/warning tokens,
and quiet observation/reset timestamps. Unknown and stale snapshots show text instead of an
active meter. Token spend lives in a disclosure per host. The compact window stays scrollable.

Providers Settings uses a native Form with the shared field, button and popup
visuals. The API key uses a plain SecureField inside the same inset surface and
contrast-aware boundary as other inputs; it is cleared after submission and when
the pane closes. Provider rows expose Test, Fetch models, Remove and each model's
Use model action. Model menus show provider headers and preserve the provider/model
pair. Empty, configured, failed and models-loaded fixtures are synthetic. Provider
controls appear in `controls-states`; no additional window chrome is introduced.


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

## 15. Composer command popup

`DesignSystem/SlashPopup.swift` floats 8 pt above the existing native prompt, aligned to its width.
Use `raised`, a 10 pt continuous corner, `borderStrong` with the shared contrast-aware stroke and
raised elevation. It overlays history, keeps the composer visible, and caps the scrolling result
area to 300 pt or the available height. Rows are 46 pt with 13 pt medium names, one 12 pt description,
11 pt source tags and a quiet Terminal label. Group headings are 11 pt medium. Selection is neutral
`active` with a contrast-aware boundary; hover is `hover`. All colors come from the ten theme tokens.

The footer reads the composer-command keys from `Shortcuts.swift`. Keys stay local to the native
text editor and yield to IME composition. Loading, no commands, no matches and errors occupy the
same anchored surface. Errors use ErrorBlock with hint, copyable command and Retry. Argument hints
are prompt placeholders, never an extra caption row. Inspect popup, composer, toolbar and sidebar in
normal and Increase Contrast at both window sizes. Controls states includes a synthetic command row.

Decisions and recovery use §13's content-sized, untruncated answer rows, compact keycaps/footer and
single outer approval scroller, keeping Chat visible. Choice/feed reconciliation follows
[app.md](../spec/app.md#composer-commands-and-skills): clear both surfaces immediately, full feed frames invalidate pending dialog
reads and keep a matching card while reading.

New launch ordering and synthetic timestamps follow
[app.md](../spec/app.md#composer-commands-and-skills): no model-menu wait for configured/remembered
launches, cached or concurrent runtime fallback reads, transcript loading independent of roster loading, immediate sidebar seeding
and a synchronous queued-New guard.

Recommended answer rows retain their accent boundary under Increase Contrast; other rows use
`borderStrong`. A completed answer may suppress one status frame already in flight, then requests
fresh status and retires that fence. Never keep an indefinite fingerprint tombstone.

Pending launch failures use a viewport-bound, vertically scrollable workspace so long command
recovery text cannot enlarge the split view. Recovered login places Restart session and Recheck
in one action row; omit redundant completion captions and empty action rows.

## 16. Conversation drafts, interrupt and queue

Drafts belong to their host/unit across session refresh and app relaunch, including slash-command
popup state and failed-send recovery. Interrupt uses a secondary 24 pt button beside Send while
working, with the cataloged ⌃⇧⌘. tooltip/keycap and a loading state. Success is a short notice
between feed hairlines; errors stay in the existing bounded notice area. Escape remains owned
by the composer/slash popup/dialog and Terminal. Lifecycle Stop remains separately discoverable.

Queue rows sit immediately above the composer: `surface`, 8 pt continuous corners, shared
contrast-aware `border`, 28 pt one-line rows, 6 pt horizontal padding, 2 pt group gaps. The count
and delivery state use caption styles; text uses small, truncating with full text in help. Edit,
earlier, later and remove use shared 24 pt icon controls with tooltips. Show at most four rows
before scrolling, with a quiet remaining-row count when there are more; keep the composer visible. Editing opens the shared inline text area with
Save/Cancel. Pending/delivering/delivered state uses words, never hue alone. Every theme and
Increase Contrast keeps the same semantic tokens and boundaries. Controls states includes
Interrupt and queue edit. Synthetic chat-draft-a/b, chat-interrupt-working/landed/failed and
chat-queue-1/3/many cover the feature at both sizes and contrasts.

Retain acknowledged queue IDs in conversation preferences across paging, eviction and relaunch
([app.md](../spec/app.md#durable-conversation-drafts-and-queued-sends)).

## 17. Composer attachments

`DesignSystem/AttachmentChips.swift` draws typed draft attachments in a 32 pt bounded strip
above the native text editor (28 pt single-line chips, 4 pt gaps, 6 pt continuous corners,
`inset` fill and contrast-aware `borderStrong`). Names truncate with full paths in help;
11 pt metadata shows file size or an explicit Uploading/Retry/Unsupported state. Images use
20 pt local thumbnails. Remove uses the shared 24 pt icon control; the paperclip uses the
existing 28 pt icon button in the footer. Text-file names open a compact range popover using
AField and shared buttons. Keep all attachment controls keyboard-focusable and label every
remove action with its file name. No modal alerts or new colors.

Sent-message chips use 24 pt height, functional file/image glyph, name and size. A narrow
bubble falls back to a compact count/names with full paths in help. Queue rows retain their
28 pt height and add one quiet attachment count. Errors use the bounded composer notice
area with message/hint/copy command, and failed files remain in the draft. All ten themes and
Increase Contrast use identical geometry. Controls-states includes an attachment specimen.
Preview `chat-attach-empty/file/many/failed/unsupported/queued/uploading/sent/range` at both sizes.

## 18. Conversation find and history search

Conversation find sits immediately below the unified toolbar inside the existing detail column.
All find and search geometry scales through `Space`; text uses `.appSystem` or `textStyle`,
including highlighted markdown and inline code. The sizes below describe Actual Size.
Use a native plain field inside the 28 pt inset shared-control surface, 8 pt internal field gutters,
6 pt row gaps, 16 pt outer horizontal gutters and 8 pt vertical padding. Counts are caption-sized;
previous, next and close are 24 pt quiet icon buttons. Search earlier history is one quiet 24 pt row.
Earlier results scroll independently at a maximum 180 pt, keeping the composer reachable. Full history
uses the native ASheet frame, a shared AField and compact grouped result rows: 8 pt horizontal, 6 pt
vertical padding, 3 pt text gap, three-line snippets and quiet session/date metadata. Empty, loading,
indexing and inline ErrorBlock states occupy that same surface; no additional modal alert.

Match ranges use accent text and an underline; the current occurrence has a double underline.
The token accent-soft background is supplementary, so native text renderers that omit inline background
still expose matches. Every field/result boundary uses the shared contrast-aware stroke in all ten
themes. ⌘F is contextual Chat find/sidebar filter; it passes through in Terminal. ⌘G / ⇧⌘G are active
only for the open conversation find and yield to composer editing and other fields. ⇧⌘F searches all
conversations. Include these in the §8 shortcut audit and Conversation reference.


## 19. Model presentation

Composer model chips and model menus show the roster's readable label and the model
provider's monochrome mark. Resolve roster entries by the exact provider/model pair;
custom providers never inherit the runtime vendor's mark. Missing labels use a generic
separator/version formatter; unknown providers use a neutral model glyph. Keep exact
identifiers in selection/CLI requests and in model tooltips/custom-ID entry. Provider
marks use the shared text token and 14 pt box; preserve their aspect ratio. The composer
chip permits 160 pt before truncation so common model names remain readable.

### Programmatic sessions

The source list is a minimal recursive file tree built from `unit.parent` on each host.
Parents begin collapsed. Their existing row carries a plain direct-child count and trailing
triangle; the activity dot remains the status indicator. Every depth uses the same 32 pt row,
13 pt label and a further 16 pt indent. Do not add group headers, cards or status badges.
Left collapses a branch, then selects its parent; Right expands. Filtering shows matching units
as roots. Missing parents, cross-host references and cycles remain visible at the top level.

Command lanes open a native detail with selectable command argv, folder, host, elapsed time,
observed exit status and a bounded live output tail, plus explicit Open Terminal. Finished
programmatic units show a surface-token result card above their read-only native conversation:
status, summary, available commits/links, BLOCKED/ASSUMED notes and denied commands. Missing
command metadata stays explicitly unknown; absent optional result sections are omitted. Recorded final text is available in a disclosure.

Running programmatic conversations have no composer or answer controls until Take over is
chosen. It enables typing for that unit's session only, in this app process. Finished units
remain read only. Take over uses the existing secondary button, with Tab/Space discovery and
no global key. Chat failures remain in place with their reason, Retry and Open Terminal;
never select Terminal automatically because a runtime or transcript is unavailable.

Synthetic screens `programmatic-tree/command/finished/running/takeover/unavailable` cover these
states; Take over also appears in `controls-states`. Use the usual all-theme, two-size and
normal/increased-contrast matrix on an eligible preview host.
