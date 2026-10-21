# Airship for Mac: design system

The authority for everything visual and interactive in `app/`. Where it conflicts with `docs/spec/app.md`, this document wins and §11 lists the edits to make there. It never changes the data contract: every read and action is still an `airship … --json` call from `cli.md`.

Notation: sizes are points. "1px" is one device pixel (`1 / displayScale`). Keys: ⌘ command, ⇧ shift, ⌥ option, ⌃ control, ⏎ return, ⌫ delete, ⎋ escape.

---

## 1. Principles

1. **One question, answered in a glance.** The window exists to answer "does anything need me?" Needs-you is the only thing allowed to be loud; everything else is quieter than it.
2. **Hairlines, not boxes.** Structure comes from 1px dividers, spacing and type weight. Filled surfaces are reserved for things that float (sheet, palette, popover, toast) and for one inline card: a Needs-you card.
3. **One accent, three state hues.** Indigo is the only chromatic colour that is not a status. Green, amber and red are states, never decoration. Amber always means "attention or unattended"; the accent is never amber.
4. **Typography is the system.** Hierarchy comes from size, weight and colour. Tabular numerals wherever a number can change. No SF Symbols; the only marks are the hairline glyph set (§2.8), the status mark, the permission mark and the brand mark.
5. **Short labels, deep ⓘ.** Labels are one to three words and fit on one line at the narrowest width. Any sentence longer than one short clause lives behind an `Info` affordance (tooltip on hover, popover on click).
6. **Keyboard first, shown quietly.** Every action has a shortcut (§8), a menu item and a palette entry, all generated from one table so the four surfaces cannot disagree.
7. **Both appearances are first-class.** Every token has a hand-chosen light and dark value. Every screen is verified in both at 360×480 and 1440×1000.
8. **States are designed.** Every list, card, sheet and pane has an explicit empty, loading, error and stale state (§9).
9. **Fast, subtle motion.** 120–200 ms, ease-out, opacity and ≤ 4 pt translation. Nothing bounces. Reduce Motion removes translation and turns spinners into pulses.
10. **Design-system only.** Every control comes from `DesignSystem/`. No stock button, toggle, picker, disclosure, progress or alert anywhere else (enforced by a test, §10).

---

## 2. Tokens

All tokens live in `DesignSystem/Tokens.swift` (replacing `Palette.swift`; the `P.*` namespace is kept). Colours are `NSColor(name:dynamicProvider:)` pairs so SwiftUI resolves them per appearance. The appearance follows the in-app setting (System / Light / Dark) via `NSApp.appearance`.

### 2.1 Colour

Neutrals are near-achromatic with a 1–2 % cool bias so SF Mono and the status hues never fight the surfaces. Elevation order in both appearances: `canvas` (terminal) → `sidebar` (list) → `surface` (cards, inputs) → `raised` (floating). Never derive a token with opacity; use the `*Soft` tokens.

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
| `accent` | `#4A58D8` | `#7C88F4` | primary buttons, focus ring, links, working mark, selection bar |
| `accentHover` | `#3F4CC7` | `#8F99F7` | primary hover |
| `accentActive` | `#3542B3` | `#6B78E8` | primary pressed |
| `accentText` | `#4150CF` | `#9AA4F8` | accent-coloured text on any neutral surface |
| `accentSoft` | `#EDEFFC` | `#1E2140` | drop-target tint, info chips, selected palette row |
| `onAccent` | `#FFFFFF` | `#0E0F12` | text on `accent` |
| `okFg` / `okDot` / `okSoft` | `#1C7A47` / `#22A35E` / `#E6F6EC` | `#5FD08A` / `#3DBF72` / `#13261B` | idle, done, pass |
| `warnFg` / `warnDot` / `warnSoft` | `#9A5A05` / `#DB8A12` / `#FBF1DF` | `#E8B45A` / `#E09A2A` / `#2D2412` | asked, waits, warnings, **Unattended**, stale policy |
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

**Terminal theme:** background `sidebar`, foreground `text`, cursor `accent` (2 pt bar; hollow block when the pane is unfocused), selection `selection`. ANSI: black `text`-inverse (`#17171B` / `#0E0F12`), red `badDot`, green `okDot`, yellow `warnDot`, blue `accent`, magenta `#A15BD8` / `#C48BF0`, cyan `#1E8FA6` / `#5BC4D8`, white `#E3E3E8` / `#EDEEF1`; bright variants +12 % lightness.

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
| terminal | 12 / 1.2 | SF Mono | — | ⌘+ / ⌘− in 1 pt steps 8–28; ⌘0 resets |

Rules: one `title` per sheet; body copy is never bold; never two weights on one line unless one is `text2`. Rows never wrap: primary line `lineLimit(1)` tail-truncated; paths and ids middle-truncated. Card questions, dialog text and banners wrap to 3 lines, then an inline "more".

### 2.3 Spacing

4 pt base. Allowed: `2 4 6 8 12 16 20 24 32 40`.

| Name | Value | Use |
|---|---|---|
| `gutter` | 16 | list left/right inset; Settings and sheet side padding is 20 |
| `markCol` | 24 | leading column holding the 16 pt status mark; text starts at `gutter + markCol + 8 = 48` |
| `rowH1` / `rowH2` / `rowH3` | 32 / 44 / 60 | one line / two lines / two lines + one chip row |
| `headerH` / `footerH` | 44 / 40 | main window header and footer; terminal header is also 44 |
| `hostH` | 36 | host header row |
| `groupH` | 24 | ORCHESTRATORS / LANES / AGENTS label row |
| `sectionGap` | 12 | between host sections; between Needs-you and the first host |
| `cardPad` / `cardGap` | 12 / 8 | inside and between Needs-you cards |
| `controlGap` | 8 | between buttons |
| `formGap` | 12 | between fields in a sheet |
| `sheetPad` | 20 | sheet inner padding |

One left text edge: host labels, group labels, unit names, card text and empty-state text all start at x = 48. Section titles (NEEDS YOU, MOVES) start at x = 16.

### 2.4 Radius

| Name | Value | Use |
|---|---|---|
| `r1` | 3 | chips, key caps, meter bars, inline code |
| `r2` | 5 | buttons, inputs, segmented, row hover/selection, menu rows |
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

No SF Symbols. A hairline glyph set drawn as `Path`s, 1.5 pt stroke, round caps, in a 12 pt box (`sm`) or 16 pt (`md`): `chevronRight`, `chevronDown`, `close`, `more` (three 2 pt dots), `search`, `plus`, `check`, `arrowRight`, `arrowUp`, `info` (ring + dot + stem), `refresh` (open arc + head), `folder`, `file` (page with a folded corner), `sidebar` (rounded panel with a left column), `external`. Colour `text2`, hover `text`. They appear only in icon buttons, inputs and list affordances, never as decoration.

---

## 3. Components (`DesignSystem/`)

Files: `Tokens`, `Glyphs`, `Buttons`, `Controls`, `Rows`, `Chips`, `Marks`, `Info`, `Sheet`, `Toast`, `States`, `KeyCap`, `CommandPalette`. Names below are the names code uses.

### 3.1 `AButton(label, kind:, size:, key:, loading:)`

Sizes: `sm` 24 h / 8 pad / `captionMedium`; `md` 28 / 12 / `bodyMedium`; `lg` 32 / 16 / `bodyMedium`. Min width 64 for `md`/`lg`. Radius `r2`. Label never wraps. Optional trailing `KeyCap` at 60 % opacity at every size (the 14 pt `compact` cap at `sm`, so a toast's Undo ⌘Z, a Copy ⇧⌘C and an inline Send ⏎ show their keys); hidden only below a 360 pt column. Optional leading `glyph` from §2.8 in the label colour (the footer's `+ New` uses `plus`; a typed "+" is never a glyph).

| Kind | Rest | Hover | Pressed |
|---|---|---|---|
| `primary` | `accent` / `onAccent` | `accentHover` | `accentActive` |
| `secondary` | `surface` / `text` / 1px `borderStrong` | `hover` | `active` |
| `quiet` | none / `text2` | `hover`, text `text` | `active` |
| `destructive` | none / `badFg` / 1px `badFg` 40 % | `badSoft` | `badSoft`, border 100 % |
| `destructiveFilled` | `badFg` / `onBad` | darken 6 % | darken 10 % |
| `link` | none / `accentText`, no padding | underline | — |

States: disabled = 40 % opacity, no hover; `loading` replaces the label with a 12 pt arc in the label colour and freezes the width; focus ring per §2.5. `.help()` is mandatory and includes the key: `"Reconnect  ⌘R"`. Exactly one `primary` per sheet or card. `destructiveFilled` appears only as the armed step of `AConfirm`.

**`AConfirm`**: a `destructive` button that, when pressed or when its shortcut fires, becomes `destructiveFilled` with the verb and object ("Stop planner") for `m.arm`; a second press, ⏎ or the same shortcut confirms; ⎋, click-away or the timeout disarms. No modal alerts anywhere in the app.

### 3.2 `AIconButton(glyph, size:)`

22 × 22 (`sm`) or 28 × 28 (`md`), radius `r2`, glyph `text2` → `text` on `hover`. Always `.help("Close  ⌘W")`. Used only for close, reconnect, more, info, search, clear, folder.

### 3.3 `ASegmented`

Track `inset`, radius `r2`, height 24 (`sm`) or 28 (`md`), 2 pt inner padding. Selected segment: a `pill` with a 1px `pillBorder` hairline in both appearances (light: white on `#F1F1F4`; dark: `#3A3D47` on `#1E1F24`, 1.5:1, so the state never rests on text weight alone), `text` medium; others `text2`. Pill slides with `m.hover`. ←/→ move when focused; ⌘1–n select inside the owning sheet. Max 4 segments; beyond that `APopup`.

### 3.4 `AField`, `ATextArea`

Height 28, radius `r2`, `surface` fill, 1px `borderStrong`, 8 pt side padding, `body`, placeholder `text3`. Label above in `captionMedium` `text2` with a 4 pt gap and an optional trailing `Info`. Focus per §2.5. Error: border `badFg`, one `caption` line in `badFg` beneath; errors appear after blur or submit. Optional leading `search`/`folder` glyph, trailing clear `×`. Text area: 2–6 lines then scrolls. `mono` variant for ids, refs, paths.

### 3.5 `ASwitch`, `ACheck`

Switch 26 × 16, track `borderStrong` → `accent`, knob 12 pt white, `m.hover`. Check 14 × 14 radius `r1`, `borderStrong`, checked `accent` fill + `check` glyph in `onAccent`. Label `body` to the right; the whole row is the hit target; Space toggles. An `Info` follows any label that needs explanation.

### 3.6 `APopup`

A `secondary` button with a left-aligned value and a trailing `chevronDown`; opens an `AMenu`, or custom popover content when the chooser is richer than a list (the New sheet's Model row opens `ModelControls`). Shows the value, never the label. The label sits above the control in `captionMedium` `text2` (the sheet form idiom of §3.4, so Model · Effort · Applies line up); `stacked: false` puts it to the left for inline rows. Width hugs content, max 240 (the Model row widens it to 340 so the id, effort, context and chip fit). An inherited value is `muted` (`text2` at full opacity, never a dimmed button, which reads as disabled) with a neutral `badge` chip ("default") after it.

### 3.7 `AMenu`

Native `NSMenu` for the context menu and the menu bar (they are a discoverability layer). Custom `AMenu` (`raised`, `r3`, `shadow.raised`, 6 pt padding, 28 h rows, `small`, hover `hover`, key caps right-aligned in `text3`) for popups and the header's more-menu. Destructive items last after a separator, drawn `badFg`; disabled items `text4` with the reason as tooltip. Submenus open right with `chevronRight`.

### 3.8 `AChip(text, tone:, hint:, url:)`

18 h, 6 pt side padding, `r1`, `captionMedium`, tone per §2.1. With `url`: trailing 10 pt `external` glyph, opens in the browser. Max width 160, tail-truncated. Chips never carry other icons or wrap.

### 3.9 Marks

- **`StatusMark(activity)`**: 16 × 16 box, 7 pt dot. Working: dot + 100° arc 1.5 pt in `accent`, `m.spin`. Refreshing: dashed arc. Needs you: `badDot` + still 1.5 pt ring. Asked: `warnDot` + 1.25 pt ring. Idle/done: `okDot`. Running: `accent` dot. Shell/stopped: `text3` at 60 %. Failed: `badDot`. Moving: one centred mark, a hollow 14 pt `text3` ring with a 7 pt `arrowRight` inside it (never two shapes side by side). Unknown: `text3` dot + dashed ring. Stale: last mark at 45 % + dashed ring, never spinning. Tooltip: the two-line `ActivityInfo.tooltip`. The legend is generated from `Activity.allCases`.
- **`PermissionMark(mode)`**: a 7 pt mark, always paired with its label (`captionMedium`): `ask` = 1.25 pt ring `text3`, "Asks first"; `auto` = filled dot `text3`, "Auto-review"; `unattended` = filled dot `warnFg`, "Unattended", on a `warnSoft` pill (20 h, `r2`, 6 pt padding) with `warnFg` text. Stale or degraded policy appends a 4 pt `warnDot` whose tooltip says which. Wherever it is clickable it sits on an `APill` (below) that opens the Permissions sheet. The label is never dropped, even at narrow width.
- **`APill(help:, key:) { … }`**: the clickable pill around a mark or a short label: 20 h, `r2`, hover `hover`, pressed `active`, focus ring, mandatory tooltip with the key. The host header's permission pill, Settings' permission cells (`PermissionBadge`) and the footer's "N hosts unattended" are all `APill`s; nothing in the app is a bare `Button`.
- **`CheckMark(grade)`**: 14 pt rings: fail `badFg` + `close`; wait `warnFg` + clock hand; warn `warnFg` + dot; info `text3` ring; pass `okFg` + `check`.
- **`Badge(count)`**: 16 h pill `full`, `badFg` fill, `onBad` `captionMedium`; Needs-you count and the Dock badge mirror.

### 3.10 `Info(text, code:, link:)`

The `info` glyph in `text3` (`text2` on hover), placed 4 pt after the label it explains, centred on the x-height. Two sizes, chosen by the text it follows: `md` (14 pt ring, 1.25 pt stroke) after `body`, `bodyMedium`, `heading` and `title`; `sm` (12 pt ring, 1 pt stroke) after `small`, `caption`, `captionMedium`, `micro` and mono text, where the 14 pt ring would be taller than the cap height and the heaviest thing on the line. `ALabel`, `ABlockLabel`, `ANote`, `ABanner` and the Settings row label pick `sm` themselves (`InfoSize.after(style)`); both sizes keep an 18 pt hit box. Hover 400 ms → tooltip; click or ⏎ → `raised` popover (`r3`, `shadow.raised`, 10 × 12 padding, max width 280, `small` `text`, optional `monoCaption` block, optional "Learn more" link). ⎋ or click-outside closes. VoiceOver: "info, <text>". Rule: any sentence over ~60 characters that is not a card's primary content moves into an `Info`.

### 3.11 `ARow`

```
[mark 16 in 24 col] [name bodyMedium] [age caption text3] ······ [meter 36×3] [⌘n]
                    [secondary small text2, one line]
                    [chips, flow, one row max; "+N" chip beyond]
```

Heights per §2.3. Hover `hover` `r2`, inset 8 pt from the column edges. Selected (keyboard): `active` + a 2 pt `accent` bar at x = 0, full height, radius 1. Stale: text in `text3` (still ≈ 4.6:1; `text4` is never the sole carrier of a name), chips and the context meter at 60 % so the row fades as one unit, the dashed mark carries the state, no hover. Ghost (moving/arriving): 55 % opacity. Click opens the terminal; ⌘-click selects without opening; right-click or the hover-revealed `more` button opens the context menu. The `⌘n` key cap (first nine rows, visual order) appears while ⌘ is held for 300 ms.

`AHostHeader` (36 h, sticky): reachability dot 6 pt `accent` (dashed `text4` when stale) in the same 16 pt box inside the 24 pt mark column as a row's mark (so dot and status marks share one centre, x = 32), label `heading` starting at the text edge (x = 48), id `monoCaption` `text3` when different, "this Mac" `AChip(neutral)`; right group: `PermissionMark` + label, memory meter (5 bars 3 × 9, `text4` track, `text2` fill, `badDot` below 15 %), capacity `caption` `text3` tabular ("4/8 · heavy 1/2", tooltip "4 of 8 slots · heavy 1 of 2"), `more`. Below 380 pt the capacity label hides first, then the meter, then "this Mac"; the permission label never hides. A second 20 h line appears only for "not reporting · 40 s" (`caption` `warnFg`) or a drop hint.

`AGroupHeader`: `micro` `text3`, 24 h, at x = 48, only when the group is non-empty.

`ADisclosure`: 28 h `quiet` row, 10 pt `chevronRight` rotating 90° (`m.fast`), `small` `text2` label ("Other panes · 3"), trailing count tabular. ←/→ collapse/expand when selected; ⌥-click toggles all siblings. Content indents to x = 48. `PanelDisclosure` (a card's "Context") is the inline form without the row fill: focusable the same way (← → Space), and the focused decision card routes ← → to it.

### 3.12 `ASheet(title, subtitle:, width:)`

Height: the body measures its content and the sheet fits it; the body scrolls only past window − 32 (minus the title row and footer). A one-field sheet is a one-field sheet.

```
title (title 15) ···································· [Info optional]
subtitle (small text2, one line, optional)
───────────────────────────── hairline
body (scrolls, 20 pt padding; max height = window − 80)
───────────────────────────── hairline
[destructive/quiet left]            [Cancel ⎋] [Primary ⌘⏎]
```

Widths: `narrow` 400, `default` 480, `wide` 560; `ASheet` itself clamps to the presenting window − 32 (never below 280), reading the width the presenter publishes (`sheetPresenterWidth`: the main and Settings windows and the preview stage) or, failing that, the sheet's parent window. The Keyboard sheet drops to one column when its body is narrower than 440. `canvas` fill, `r4`, `shadow.float`, `scrim` behind; `m.panel` in, `m.exit` out. Buttons `md`, 8 pt gap, key caps shown. ⎋ or ⌘. cancels; ⏎ runs the primary unless a text area is focused (then ⌘⏎). Busy: the primary shows the arc, the body drops to 60 %, Cancel stays live. Errors render as an `ErrorBlock` above the button row, never as a toast while the sheet is open.

### 3.13 `KeyCap`

`captionMedium` in a 16 h box (min 16 w), `r1`, `inset` fill, 1px `border`, `text3`; the `compact` form is a 14 h box with 3 pt side padding, used by `sm` buttons. Modifier order ⌃ ⌥ ⇧ ⌘, then the key. Escape is written **esc** (U+238B renders as a circled arrow in SF Pro and reads as reload), space "Space", tab "Tab"; the table keeps the symbols and the spoken form says "escape". Appears in menus (system-drawn), palette rows (right column), tooltips (as text, two spaces before the key), sheet action rows (60 %), the ⌘/ reference and the footer's `+ New`. Never in body copy.

### 3.14 `AToast`

Bottom-centre of the list column, 12 pt above the footer, width min(480, column − 32), `raised`, `r3`, `shadow.raised`, 10 × 12 padding, a 3 pt left bar in `okDot` / `warnDot` / `badDot`: errors are `bad`, an armed two-step confirm is `warn`, every other toast is a success in `ok`. One `small` line; errors add a `caption` `text2` hint and a `mono` command with "Copy ⇧⌘C" (the chord is bound on the button itself, as on an `ErrorBlock` and a check row, so it fires wherever the button is). Trailing `sm` `quiet` actions ("Undo ⌘Z", "Send when ready") with their compact caps, and `close`. The component owns its height (`fixedSize` vertical). Auto-dismiss 6 s; 30 s for Undo; never for errors. One toast at a time, the newer replaces with `m.fast`. ⎋ or ⌘. dismisses when nothing else is focused. Copy rule: verb first, no trailing period ("Restarted planner"; "Saved · box-a applies it when reachable"); a success with no message shows nothing, and `Store.action` shows no bare "Done" at all while a sheet is open or when the caller passes `silent` (sheets load their previews through `cli.run`, never `action`).

### 3.15 `ABanner(tone:)`

Full-width inside the gutter, `warnSoft` / `accentSoft`, `r3`, 10 × 12 padding, one `small` line + optional `Info` (centred on that first line, even when a `caption` detail line follows) + up to two `sm` `quiet` actions on the same line (wrap below 380 pt) + `close`. Used for the evacuate offer and the framework warning.

### 3.16 `ErrorBlock`, `EmptyBlock`, `LoadingBlock`

- `ErrorBlock`: 1px `badFg` 40 % outline, `r3`, 12 pt padding; `small` `badFg` (envelope `message`), `small` `text2` (`hint`), a `mono` command line with "Copy ⇧⌘C" (bound on the button, so it works inside a sheet) when the hint contains one, optional `secondary` "Try again". Never a red fill.
- `EmptyBlock`: left-aligned in the gutter at x = 48; the title and line measure 320 at most, the action row takes the column; `heading` title, one `small` `text2` line, then 1–3 `md` buttons in one row whenever they fit (first `primary`; they stack only below ~380 pt), each with its key cap. No illustration.
- `LoadingBlock`: three skeleton rows (`inset` bars 12 h, widths 60/40/50 %, `m.pulse`), shown only after 300 ms. Never a centred spinner for lists; feed frames keep the last rows instead.

### 3.17 `CheckList`

Rows 28 h min: `CheckMark` at x = 0, heading `small` `text`, detail `small` `text2`, remedy `small`, command as `mono` chip with "Copy fix ⇧⌘C" `sm` `quiet`. Grouped fail → wait → warn → info; pass collapsed into an `ADisclosure` "N passed". All non-pass empty: one `okFg` line "All N checks passed". The Swift side formats raw values it receives (`True` → "yes", `(3, 7)` → "3.7", `None` → "—").

### 3.18 `CommandPalette` (⌘K)

Width min(560, window − 32), top offset 48, `raised`, `r4`, `shadow.float`, 1px `border`, `scrim`. Input row 44 h: `search` glyph `text3`, the field in `search` (15 / 20 regular), placeholder "Search or type a command…", trailing `⎋` cap. Results: up to 8 visible rows of 32 h; with an empty query, grouped under `micro` headers CREATE · NEEDS YOU · UNITS · HOSTS · OTHER PANES · HISTORY (search only) · AIRSHIP; with a query, one ranked list. Row: leading 16 pt mark (status mark, permission mark, `plus`, or `info`), title `body`, subtitle `caption` `text2` after `·`, right: group `micro` `text3` then key caps. A cap names only a chord that runs that exact command: Needs-you rows carry none (⌥⌘J is "Next decision", not a chord to one decision). Selected: `hover` + the accent bar. Destructive entries draw `badFg`; armed, the right side reads "⏎ again to confirm". A query matching a role's `ref.pattern` puts "<Role> <ref>" entries first with an `info` chip "lane". Footer 28 h `caption` `text3`: `↑↓` · `⏎ run` · `⌘⏎ run and keep open` · `⎋`. ⎋ or ⌘. closes. Empty: "No matches" centred in 80 h. Every §8 action is a palette entry with its key cap, including Appearance: System / Light / Dark (⌃⌘1–3) and App icon: <name>.

---

### 3.19 Quit HUD (`HoldToQuit.swift`)

A ⌘Q tap never quits (app.md §13). It shows a borderless, non-activating panel centred on the key window's screen, above full-screen apps and on every Space, ignoring the mouse: 248 × 76, `r4`, behind-window `hudWindow` blur, 1px `border`, the system shadow. "Hold ⌘Q to Quit" `title` `text`, 12 pt above a 176 × 4 capsule bar (`border` track, `accent` fill) that fills linearly over 1 s while ⌘Q is held. Holding to the end quits. Letting go of Q or ⌘ (or the app losing focus) first empties the bar with `m.exit` and the panel fades out 1.5 s later; a new press restarts it. Fades in over 120 ms and out over 200 ms (halved under Reduce Motion). Key repeats never reach the menu bar. Quit chosen with the mouse (Airship › Quit, the Dock) quits at once. Settings → General → "Hold ⌘Q to quit" (on by default) turns it off.

## 4. Brand

The dirigible is removed everywhere: `Icon/mark.svg` (deleted), `Icon/render.swift` (rewritten), `Resources/Airship.icns`, the `airplane` symbol in onboarding, `app.md` §17.1. The app never ships a PNG of its own logo. The mark's geometry lives in one table in `Icon/Mark.swift`; the icon renderer compiles it, the app draws it through `BrandMarkShape` (the file is symlinked at `DesignSystem/BrandMark.swift`), and the hand-authored SVGs in `brand/` carry the same paths. Usage rules are in `brand/README.md`.

### 4.1 The mark: Apex

A solid capital A whose apex is lifted clear of the legs by one horizontal cut. It reads as an A, as a peak with something riding just above it ("a little above everything"), and as lift-off. Not a ship, balloon, plane or cloud. One colour; at 16 px it is still three rows (apex, cut, crossbar); distinctive at 1024.

Geometry on a 24-unit grid (origin top-left, y down):

| Element | Standard | Small (≤ 16 pt / 20 px) |
|---|---|---|
| apex point · baseline · half-width at the baseline | (12, 2) · y 21 · 10.6 | same |
| the cut (the lift) | y 8.2 → 10.4 | y 7.6 → 10.8 |
| leg width (horizontal) | 5.5 | 6.0 |
| inner notch apex (where the legs' inner edges meet) | y ≈ 11.9 | y ≈ 12.8 |
| radii: apex · baseline · notch · cut corners · inner baseline | 1.9 · 1.3 · 0.8 · 0.3 · 0.5 | 1.9 · 1.3 · 1.0 · 0 · 0.5 |

The 16 and 32 px icon reps are not scaled from the table at all (scaling turned the apex into a floating 2 × 2 dash over a chunky inverted U): `Icon/render.swift` sets them pixel by pixel (`PixelMark`). Each row is `(width, notch)` centred on the axis; `nil` is the cut. 16 px: a 12 px tile at (2, 2), the mark 9 × 9 at (3, 3): apex 1 → 3 px, a 1 px cut, a 5 px crossbar, then 2 px legs whose notch opens 1 → 3 → 5 px. 32 px: a 26 px tile at (3, 3), the mark 21 × 18 at (5, 6): apex 1 → 3 → 3 → 5, a 2 px cut, two 9 px crossbar rows, then 3 px legs. The tile snaps to whole pixels and drops its highlight and shadow at these sizes. The `tiny` geometry row (cut y 6.8 → 11.4, legs 7.0 u, notch radius 1.2) stays for any other sub-40 px use. The renderer writes `.build/icon-<id>-{16,32}@8x.png` for every tile to check the grids by eye.

The band between the cut and the notch is the A's crossbar; the cut is the signature and is never closed, tilted or equalised. Bounding box 21.2 × 19 u, centred on x = 12 and lifted 0.5 u above the canvas centre for optical centring. Variants: `standard`, `small`, `outline` (the same shapes stroked at 1.5 u with round joins; Blueprint icon only). Colour: `text` in app chrome; `#F5F5F7` on dark tiles; `#17171B` on light tiles; the accent only when the mark stands alone. Clear space = a quarter of the mark's height on every side. Minimum 12 pt in chrome.

### 4.2 Wordmark

Brand surfaces (site, README, DMG, About, social) use `brand/wordmark.svg`: a hand-drawn geometric monoline "airship" (x-height 10, ascender 14, descender 4, stroke 2.5, flat terminals, single-storey a, square i-dots floating 1.7 u above the x-height so they rhyme with the lifted apex). No font is embedded or required. Lockups: horizontal (mark 16 u tall on the baseline, gap 5.2 u) and stacked (mark 26 u, gap 7 u, centred), both in `brand/`. The wordmark is never set in the accent and never uppercase.

In-app the wordmark is never typeset: `Icon/Mark.swift` carries the wordmark's path data (`BrandWordmark`, verbatim from `brand/wordmark.svg`) beside the mark's geometry, and one component, `BrandLockup`, draws both lockups in `P.text`. The main header shows the horizontal lockup at 0.875 pt per unit (mark 14 pt tall on the wordmark's baseline, x-height 8.75, gap 4.5); About shows the stacked lockup with the mark 48 pt tall (26 units, so 1.85 pt per unit); the setup screen shows the mark alone at 24 pt. Nowhere else; no watermarks in empty states.

### 4.3 App icon: Ink (default)

Apple's 1024 grid: an 824 px tile at (100, 100) with continuous (three-segment Bézier) corners of radius 184, drawn by `Icon/render.swift`. Tile: vertical gradient `#1C1C23` (top) → `#0E0E12` (bottom), a 1 px inner highlight (white 8 %, strongest at the top edge) and, at 128 px and above, a soft shadow under the tile (black 28 %, blur 24, y −10) as the Dock expects. Mark `fill` in `#F5F5F7`, baseline width 590 px (1 u = 27.8 px), centred with a 12 px optical lift, under a soft shadow (black 22 %, blur 14, y −6). No texture, gloss or highlight blob. At 16 and 32 px the pixel grids of §4.1 replace the geometry and shadows and the highlight drop. Sizes 16–1024 (+@2x). Ships as `Resources/Airship.icns`; `CFBundleIconFile` stays `Airship`; `Icon/icon-1024.png` is the marketing export.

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
| `blueprint` | Blueprint | `#2440A7` flat with a 64 px grid at white 7 % (2 px lines) | `outline`, 1.5 u (≈ 42 px) stroke, `#FFFFFF`; filled at ≤ 32 px |

Dusk is the only warm colour in the system and appears nowhere else.

Behaviour (`DesignSystem/AppIconManager.swift`): choosing a tile sets `NSApp.applicationIconImage` immediately (the default resets it to the bundle's own icon) and stores `appIcon` in `UserDefaults`; `AppIconManager.applyStored()` runs at launch right after `Appearance.applyStored()`, before the first window. Unknown ids fall back to Ink. `AIRSHIP_ICON=<id>` previews one.

**Why runtime-only.** Both ways of changing the icon Finder shows for a non-running app invalidate the signature: `NSWorkspace.setIcon(_:forFile:)` writes an `Icon\r` resource-fork file and Finder flags into the bundle root, after which `codesign --verify --strict` fails with "resource fork, Finder information, or similar detritus not allowed" (verified on an ad-hoc-signed test bundle); swapping `Contents/Resources/Airship.icns` breaks the sealed resource hash the same way, and a notarized app then fails Gatekeeper. So the choice applies to the Dock, ⌘-Tab, window and About while running; Finder and Launchpad keep showing Ink, which the picker states in an `Info` ("Dock and window icon · Finder and Launchpad keep showing the default").

Picker (`DesignSystem/AppIconPicker.swift`): 48 pt tiles with names in `caption` (`captionMedium` `text` for the current one) in one row (`AFlow`, 8 pt gaps) on an `inset` `r3` well; the Settings row is `stacked` (label above the well, the well spans the pane) so six tiles never wrap into a 4 + 2 split inside the 300 pt control column; every tile has a hairline `border` ring (so Paper reads as a tile on a light canvas) and the current one `borderStrong`; hover shows `hover` behind a tile; the keyboard cursor carries the focus ring; ←/→ move, Space or ⏎ applies, click applies. The explanation lives on the Settings row's `Info`, not under the picker. Without bundled assets (a bare `swift build`) each tile shows the mark on a `surface` square so the layout still holds. The ⌘K "App icon: …" commands call the same `AppIconManager.select`.

---

## 5. Layout and resizing

### 5.1 Window

- One main window, `.hiddenTitleBar`, full-size content view, traffic lights at (12, 12). The header starts its content at x = 78 when the window is key (x = 16 in full screen).
- Minimum 360 × 480 (list only); with the terminal pane 820 × 480 (sidebar 300 + hairline + terminal 520). Default 440 × 760. Opening the terminal grows the window to max(current, 1040) wide if the screen allows, `m.panel`, and restores the previous width on close if the user has not resized since.
- Sidebar 300–600, default 400, persisted. Divider: 1px hairline with an 8 pt invisible grab zone, cursor `resizeLeftRight`, double-click resets to 400.
- Below 820 wide with a terminal open, the terminal overlays the list full-width with a `quiet` "‹ List" button in its header (⌥⌘← also returns). The window never forces itself wider than the screen.
- Settings: its own window, 720 × 560, fixed width, height 480–800, reopens on the last pane.
- Sheets per §3.12; popovers max width 320, flip to stay on screen; palette per §3.18.

### 5.2 Column rules

- The list is one `ScrollView` + `LazyVStack(pinnedViews:)`: banners, Needs you, Moves, host sections (sticky headers), empty state. Header and footer are pinned.
- Nothing is wider than the column. Rows truncate, chips flow to one row then "+N", cards wrap. Never a horizontal scrollbar.
- Width classes: **narrow** < 380, **regular** 380–520, **wide** > 520.
  - narrow: header shows mark + wordmark + `search` only; host header shows permission label + `more`; footer keeps `+ New` and `quiet` "Settings" (the ⌘N cap goes) and the unattended warning drops the word "host" ("1 unattended") but keeps its count and a 16 pt gap before Settings; chips 2 + "+N"; compact Needs-you rows drop their action button below 440 (⏎ expands) and their meta falls back to the age before the question loses words (the trailing group never exceeds 36 % of the column), and below 400 the meta leaves the row for the tooltip so the question has the whole line; move rows fold Retry / Finish / Bring back… / Another host into one `more` menu below 420 and the state chip truncates before the unit name.
  - wide (no terminal): content keeps a max width of 720 and is centred in the window (a capped column reads best centred; the header's content, the toast, the ⌘F filter field and the footer's content centre with it, so the whole window reads on one grid; the header's wordmark still clears the traffic lights when the column starts under them); rows read the column's width, not the window's. The Setup column centres too and sits above the middle (top padding 18 % of the height).
- Height < 560: Needs-you shows compact rows only until ⏎; section headers stop being sticky.
- Empty space below the content stays `sidebar`; the `EmptyBlock` anchors after the last host, never centred in the void.
- Every label has `lineLimit(1)` and either `fixedSize` or `layoutPriority` so a long host label cannot push the `more` button off-screen (label priority 1, right group fixed).

### 5.3 Terminal pane

Header 44 h: unit status mark + name `bodyMedium` + host `caption` `text2`; right: `sidebar` ("Explorer  ⇧⌘E", `accent` tint while the Explorer shows), `refresh` ("Reconnect  ⌘R") while attached, `close` ("Close  ⌘W · the session keeps running"). Hairline below. Surface inset 12 pt left, 8 pt top. Focus: clicking the surface or ⌥⌘→ focuses it; the list's selection bar drops to 50 % and the terminal cursor becomes solid; ⌥⌘← returns. Disconnected: one `ABanner(warn)` at the top of the surface "Attach ended · the unit keeps running" with `quiet` "Reconnect ⌘R" says it once; the header's `refresh` button hides while it shows, and the last output stays visible beneath. Mock mode renders the synthetic text unchanged.

### 5.4 Explorer

248 wide between the list's divider and the terminal, `sidebar` background, a 1px hairline on its right. It opens and closes as a drawer with `m.panel`: its width grows from the divider while the pane keeps its full width, leading-aligned and clipped, so nothing slides over the list and no text reflows; the hairline travels as its edge. No scroll indicators; it drops out (state kept) when the window is narrower than 300 + 1 + 248 + 1 + 516. Header 44 h: "Explorer" `bodyMedium` + root path `caption` `text2` (head-truncated); right: `more` (an `AMenu`: Show hidden files ✓, Reveal the unit's folder) and `close` ("Close Explorer  ⇧⌘E"). Rows 24 h, `r2`, inset 4 pt, 12 pt indent per level: `chevronRight`/`chevronDown` `sm` `text3` (folders only), `folder`/`file` `sm` `text2`, name `caption` (`text` for folders and the unit's path, `text2` for files), middle-truncated. The unit's folder: `accentSoft` fill, glyph `accent`, name `captionMedium`, an `info` chip with the unit's name. Selected `active`, hover `hover`. A file drag shows the system drag image; the terminal accepts it as a copy. Copy per app.md §11.3.

---

## 6. Screens

Each section gives structure, final copy, what moved into `Info`, and keys. Behaviour not mentioned is unchanged from `app.md`.

### 6.1 Main window

```
┌ 44 header ─────────────────────────────────────────────┐
│ ▬ airship                                 ◌   ⌕ ⌘K     │  mark 16 + wordmark · reconnecting dot · search
├────────────────────────────────────────────────────────┤
│ NEEDS YOU · 3                             Accept 2 ⇧⌘A │  micro + count · AConfirm sm (≥ 2 recommendations)
│ ┃ Enable the new retry path behind a flag?            │  expanded card (focused)
│ ┃ planner · studio · 3m                      Context › │
│ ┃ ┃ Yes, default off                                   │  recommendation block
│ ┃ [Accept ⌘⏎] [Ship it on] [Remove it]                 │
│ ┃ [Answer…                                        ⏎ ]  │
│ ◉ Permission · review-api · studio          Yes   No   │  compact dialog row
│ ◉ Keep the larger cache?  moving → box-b    Queue      │  compact decision row
│ MOVES                                                  │
│ ▲ build-retry  frozen  box-a → box-b  ⓘ  Retry · Bring back… │
├────────────────────────────────────────────────────────┤
│ ● Studio  THIS MAC          ○ Asks first ▮▮▯▯ 4/8  ⋯   │  host header (sticky 36)
│   ORCHESTRATORS                                        │
│   ◐ planner           12m   Checking the test suite ▬▬ │
│   LANES                                                │
│   ● build-auth         4m   Waiting for the next task  │
│   ◉ review-api              Permission needed          │
│   › Other panes · 3          › History · 7             │
├ 40 footer ─────────────────────────────────────────────┤
│ + New ⌘N              1 host unattended      Settings  │
└────────────────────────────────────────────────────────┘
```

**Header.** Left: mark + wordmark. Right: a 6 pt `warnDot` pulsing (`m.pulse`) while the feed is down, tooltip "Reconnecting · last frame 12 s ago · rows show their last state"; the `search` icon button with a `⌘K` cap (cap hidden narrow), tooltip "Search and commands  ⌘K". Hairline below appears only once the list is scrolled (`m.hover`).

**Footer.** Left: `+ New` `secondary` `sm` (the `plus` glyph, not a typed "+") with cap ⌘N: a click does what ⌘N does, open the New sheet for the last-used kind; a `chevronDown` icon button beside it (and a right-click on the button) opens the kind menu: Orchestrator ⇧⌘N · Lane ⌃⌘N · Agent ⌥⌘N · ─ · Add machine… ⌥⇧⌘N. Middle: "1 host unattended" as an `APill` (`warnDot` + `caption` `warnFg`; opens Settings → Hosts; hidden when 0; "1 unattended" below 380, never a bare dot), with a 16 pt gap before Settings. Right: "Settings" `quiet` `sm` with tooltip "Settings  ⌘,", at every width. No gear glyph.

**Filter (⌘F).** An `AField` with the `search` glyph slides in under the header; it narrows unit, pane and history rows by name, Needs-you items (question, asker, unit, host) and move rows (unit, hosts) as you type, so the first screenful is all matches; esc clears and closes it, ⌘F again focuses or clears it. The keyboard selection follows the filtered order.

### 6.2 Needs you

- Section title `micro` `text3` "NEEDS YOU" with the count as a `Badge`. Right: "Accept N" `AConfirm` `sm` when ≥ 2 recommendations are acceptable (⇧⌘A).
- **Compact by default.** Only the focused item is expanded; the first is focused on arrival. Others are 36 h rows: mark (`badDot` ring for dialogs, `warnDot` ring for decisions), question or dialog kind tail-truncated, meta `caption` `text3` ("planner · studio · 3m"), and the single most likely action as a `secondary` `sm` button (Accept, or the first dialog option). ⏎ or click expands; ⌥⌘J / ⌥⇧⌘J move focus.
- **Decision card** (`surface`, 1px `border`, `r3`, `cardPad`; focused: `borderStrong` + accent bar): question `heading` (≤ 3 lines + "more"); meta `caption` `text2` ("planner · studio · 3m"; externals "nightly-check (external) · box-a"); `ADisclosure` "Context" when present; the recommendation as a quoted block (3 pt `accent` bar, `body`); action row: `primary` `md` "Accept" (⌘⏎), alternatives as `secondary` `md` in a flow with `1`–`9` caps; `AField` "Answer…" sends on ⏎. Never "Accept recommendation": the block above says what it is. Moving decision: card at 70 %, `AChip(neutral)` "moving → box-b", primary "Queue", field placeholder "Answer after the move…", then `AChip(warn)` "queued" with tooltip "Sent when the move finishes · kept across restarts".
- **Dialog card** (attention outline): `AChip(bad)` "Permission" + `caption` `text2` "review-api · studio"; dialog text `body` (≤ 4 lines + more); options as `secondary` `md` with digit caps; "don't ask again" options are `quiet` with tooltip "Changes this project's settings for the agent"; `quiet` "Terminal ⏎". `login` / `trust` kinds show only "Terminal" and the chip "Login" / "Trust folder". Other-pane dialogs add `AChip(neutral)` "adopts first" with the `Info` "Airship takes over the pane in place; nothing restarts".

### 6.3 Moves strip

Only with terminal-state moves. `micro` "MOVES", then 36 h rows: `warnDot` / `badDot` mark, name `bodyMedium`, state `AChip` ("frozen" bad, "rolled back" warn, "cleanup pending" warn), `caption` `text2` "box-a → box-b · verify", a `sm` `Info` holding the full explanation (the `app.md` §9.4 sentences verbatim), and `sm` `quiet` actions: rolled back → "Retry" · "Another host ⌄" (⇧⌘M, the move chord); frozen → "Retry" · "Bring back…" (⌥⌘B; plus "returns by itself at 14:32" in `caption` when `self_heal_at`); release pending → "Finish". Rows are focusable: ⏎ runs the primary (Retry / Finish), Space or ⌘I opens Details. "Details" is in the row's context menu, Space, and the palette; "Copy remedy" carries ⇧⌘C; the row's menus show every key. The stepper in Move details draws pending phase labels in `text3` (rings stay `text4`); the phase of the last non-terminal event is the one in progress (arc) even when it already has a timing entry. "Bring back…" opens a `narrow` sheet (§6.12), not an alert.

### 6.4 Host section

Header per §3.11. `more` menu (also right-click): Permissions… ⌥⌘P · Models… ⌥⇧⌘, · Doctor ⇧⌘D · Reap finished lanes ⌥⌘⌫ · ─ · Evacuate… ⌥⌘E · Remove host…. Framework warning: `ABanner(warn)` under the header: "Framework unavailable · core only" + `Info` ("'mine' was not found on box-a, so lane roles are off until it is installed or compatible") + `quiet` "Settings". Drop state: the header gains an `AChip` on the right: "checking…" (neutral + 10 pt arc), "drop to move" (info), "drop to move · 2 warnings" (warn), "waits: merge in progress" (warn), or the first fail title (bad) with the section at 40 %; the section fill becomes `accentSoft` while targeted. Arriving rows are ghosts with a hollow mark and `caption` "from box-a · verifying". Unreachable: dashed dot, "not reporting · 40 s", rows stale. Empty host among busy ones: one `caption` `text3` row "No units" at x = 48; when every host is empty the single `EmptyBlock` (§6.7) speaks for all of them and no host prints "No units".

### 6.5 Unit row

Per §3.11. Line 2 = `reason` or `last_message`; idle age appended only when there is no reason. Right block: context meter when `caps.refresh` (36 × 3, `border` track, `accent` fill, `warnDot` above 85 %, `badDot` at the limit; tooltip "182K of 700K · refresh at limit (derived 70 %)") and age `caption` `text3`. Chips in order: framework chips (generic), permission ("unattended · restarts at idle", "exceeds host", "degraded"; warn), "model change at idle" (info), `model_warning` (warn), move badge (warn/bad; hover popover is the §6.12 phase stepper), "from box-a" (neutral, 10 min), `move_notes[]` (info). Hover popover after 600 ms: activity title + meaning, runtime · model · effort · ctx, session id (`mono`, click copies), started, cwd (middle-truncated), and every chip that did not fit.

Context menu: Open terminal ⏎ · Send message… ⌘⏎ · Details Space · Model & context… ⌥⌘, · Refresh context ⌥⌘R · Auto nudges ✓ ⌥⌘A · Restart ⌃⌘R · Rename… ⇧⌘R · Move to › ⇧⌘M · Copy name ⌘C · ─ · Stop ⌃⌘. · Close to history ⌘⌫. Stop and Close arm the row's inline confirm: line 2 becomes "Stop planner?  ⏎ confirm · ⎋ cancel" in `badFg` for `m.arm`; ⌘. disarms like ⎋ and never arms anything (§8.4).

### 6.6 Other panes and history

`ADisclosure`s "Other panes · 3" (suffix "· 40 of 61" when truncated) and "History · 7", side by side when both exist and the column is ≥ 380. Pane rows: mark, title `body`, `last_line` `monoCaption` `text3`; menu: Attach ⏎ · Adopt ⌘⏎ · Adopt as orchestrator… ⇧⌘⏎ · Move to › ⇧⌘M; disabled items carry `adoptable.reason` as tooltip. History rows: name `text2`, "closed 2h ago" `caption` `text3`; hover reveals "Resume" `sm` `secondary` (⏎; disabled with the entry's tooltip when not resumable) and "Forget" `sm` `AConfirm` (⌘⌫).

### 6.7 Empty states

- Initialized, no units: hosts render (without "No units" rows), then an `EmptyBlock` after the last host: "Nothing running" / "Start an agent, or take the tour with a stub runtime" / `primary` "New agent ⌥⌘N" · `secondary` "Take the tour ⌘T" · `secondary` "Add a machine ⌥⇧⌘N", in one row from ~520 pt. With no runtime detected, "Take the tour" is the primary. The tour streams its `check` events into a `CheckList` in a `default` sheet with "Keep" and "Done".
- No hosts (defensive): "No machines" / "Set up this Mac" `primary` (runs the setup screen).

### 6.8 Sheets

All use `ASheet`. Footer buttons show key caps. ⌘R re-runs any sheet's check.

- **New unit** (`default`, ⌘N): title "New" with `ASegmented` Orchestrator · Lane · Agent on the title row (⌘1/2/3; ⌘N cycles). Subtitle "Runs on Studio · ○ Asks first" (permission mark; lanes on `auto`: "Auto placement" + `Info` "The destination host's mode applies"). Fields, label above each, `formGap`: Orchestrator: Name · Host (`APopup` with permission marks) · Runtime (`ASegmented` Claude / Codex) · Goal (`ATextArea`) · Model row. Lane: Role (`APopup`) · Ref (`mono`; placeholder `ref.help`; error "Doesn't match <pattern>" after blur) · Tier ("Role default") · flags as `ACheck` rows · Host ("Auto placement" first). Lane under `none`: Name · Command (`mono`) · Arguments (`mono` area, `Info` "One argument per line") · Host. Agent: Name · Host · Runtime · Folder (`mono` + `folder` button locally; recents `APopup` remotely) · `ACheck` "New worktree" + `Info` · First prompt (optional) · Model row. Model row: an `APopup` "<model> · high · 700K" (model id middle-truncated) opening the Model popover; while the defaults apply the value is `muted` `text2` at full opacity with a neutral "default" chip and the tooltip "From Settings · choose to override" (never a dimmed button: 0.75 opacity reads as disabled); the first popup item is "Default (…)". Lane flags read as labels ("Strict") with the raw flag in their `Info`. Footer: Cancel ⎋ · Start ⌘⏎. `no_capacity` keeps the sheet open with a `CheckList` of per-host reasons above the footer; success opens the terminal.
- **Add machine** (`default`, ⌥⇧⌘N; the 480 pt width keeps every permission clause on one line): title "Add a machine". Host id (`mono`; `Info` "lowercase letters, digits, hyphens · not `all` or `auto`"), SSH alias (`mono`; `Info` "An alias from ~/.ssh/config · Airship deploys itself over it"), Label (optional), Permissions as the three radio rows below (default Asks first), typed confirmation when looser. Footer Cancel · "Add" ⌘⏎. Results: the `host add` `CheckList` beneath the fields; fails keep it open; success closes it and the section appears with a `LoadingBlock` until its first frame.
- **Permissions** (`default`, ⌥⌘P or the permission pill): title "Permissions", subtitle "Studio · studio". Three radio rows (36 h; 14 pt radio glyph; `PermissionMark` + label `bodyMedium`; one `small` `text2` clause; an `Info` holding "What can go wrong" and the exact runtime flags in `monoCaption`): "Asks first — Agents ask before running tools" · "Auto-review — The runtime approves routine actions, asks about risky ones" · "Unattended — Any command, no sandbox, no questions" (`warnFg`). Then "Affects" `small` `text2` ("planner, build-auth" or "No running units"); "Apply" `APopup` (At next idle / At next restart / Now ⓘ "Interrupts the current turn"); "Type `studio` to confirm" `mono` field only when loosening. Footer: left `link` "Undo · Asks first" with `caption` "changed 3m ago by you" (within 24 h); Cancel; `primary` "Use Auto-review" / `destructiveFilled` "Turn on Unattended" ⌘⏎, disabled until the dry run for the current choice has returned (arc while pending) and disabled with the reason "Already Asks first" while the chosen mode is the host's current one (⌘⏎ is never a no-op save). Toast: "Studio · Unattended · 3 restart at next idle" with "Undo ⌘Z" for 30 s.
- **Model & context** (`narrow`, ⌥⌘,; the same content as a 320 pt popover from create forms): title "Model & context", subtitle "planner · studio". Model `APopup` (grouped per `app.md` §8.1; Codex: `quiet` `sm` "Show hidden"; Claude: last item "Add model id…" turns the popup into a `mono` field); Effort `ASegmented` ("Default" + efforts; `APopup` above 4); Context `mono` field "70 % · 700K" with `caption` `text2` "Window 1M · assumed" and `link` "Set window…" when assumed; Codex: `caption` "Codex compacts on its own (≈ 450K)". One `caption` `text2` line "Applies at next idle" with an `APopup` (idle / restart / now) and an `Info` ("Restarts on the same conversation · context applies now for Claude, at restart for Codex"). Footer Cancel · Apply ⌘⏎ (disabled until something changed).
- **Move** (`wide`, ⇧⌘M or drop): title "Move build-auth → Box A", subtitle `mono` middle-truncated "studio → box-a · ~/.airship/worktrees/example/build-auth". Rows: When `ASegmented` "At next idle" / "Now" + `Info` ("Now interrupts and re-runs the current turn"); Permissions on box-a: `PermissionMark` + label (click opens Permissions nested; the check re-runs on close) and, when source ≠ destination, one `warnSoft` line "Ran unattended on studio · will ask on box-a" + `Info`. Three blocks whose labels are `ABlockLabel`s, the same `captionMedium` `text2` style as the field labels above them (one label style per sheet; `micro` stays with list group headers): Carries "2 commits · 1 staged · 3 unstaged · 1 untracked · 1 ignored · 1.8 MB" + ignored examples as `mono` chips; Leaves rows "node_modules · rebuilt" with `ACheck` "Leave behind" for leavable fails; Plan `caption` chips "resume · example repository · 0.0 MB · installs: package install · stops: dev server" (`warnFg` for stops). Then Checks: `CheckList`. Loading: `LoadingBlock`, subtitle "Checking…", primary in loading state. Footer: Cancel · `quiet` "Check again ⌘R" · `primary` "Move" / "Move after it finishes" ⌘⏎.
- **Send** (`narrow`, ⌘⏎): title "Send to planner", `ATextArea` (⌘⏎ sends, ⏎ newline), Cancel · Send. `not_ready` → `ErrorBlock` with `secondary` "Send when ready".
- **Rename** (`narrow`, ⇧⌘R): title "Rename planner", field prefilled, focused and selected so typing replaces it, Cancel · Rename ⌘⏎ (disabled with "Same name" while the field still holds the current name: ⌘⏎ is never a no-op).
- **Adopt as orchestrator** (`narrow`, ⇧⌘⏎): one `small` line "Restarts this agent inside Airship at its next idle" + `Info` ("Same conversation · anything typed but not sent stays put"), Name field, permission line, Cancel · "Adopt at idle" ⌘⏎.
- **Evacuate** (`default`, ⌥⌘E): title "Evacuate Studio", `ASwitch` "Include orchestrators", When `ASegmented`, plan rows "planner → box-a" / "build-auth · stays: no capacity" (`caption` `warnFg`), `caption` `text2` "Takes a few minutes · needs this Mac awake", Cancel · "Evacuate 3 units" ⌘⏎.
- **Remove host** (`narrow`): title "Remove Box A?", line "Stops showing box-a · units keep running", Cancel · `destructiveFilled` "Remove" ⌘⏎.
- **Bring back** (`narrow`): title "Bring back on studio?", line "Only if box-b is off or gone" + `Info` ("If box-b returns with a running copy you will be asked which to keep"), Cancel · `destructiveFilled` "box-b is down — bring back".
- **Move details** (`wide`): title "Move", `mono` id. Phase stepper: nine 16 pt rings joined by 1 pt lines (done `okDot`, current `accent` + arc, failed `badDot`), timings `caption` beneath; Events `mono` `caption` list; Recovery: per command a `caption` label with "Copy ⇧⌘C" on the right and the command in a full-width `MonoBlock` wrapping to three lines, never middle-truncated (a destructive command shows every flag before it is copied). Footer Close.
- **Checks** (`default`): "Doctor · Studio" / "Framework" — `CheckList`; subtitle "1 failed · 1 warning" (singular forms); footer `quiet` "Copy report ⌥⇧⌘C" (⇧⌘C stays with the rows' Copy fix) · Done.
- **Keyboard** (`wide`, ⌘/): title "Keyboard shortcuts", `AField` filter focused on open; two columns of small groups (General · Navigate · Create · Unit · Host · Panes, history, moves · Needs you · Terminal · Sheets · Palette · Settings · System) as 28 h rows (action `small` left, `KeyCap`s right), split whole at the group boundary that makes the taller column shortest, so a header never parts from its rows; labels are one verb ("Dismiss", "Open", "Option 1–9"); then STATUS, the legend from `StatusMark`. Footer Done ⎋.

### 6.9 Banners and toasts

Evacuate offer: `ABanner(warn)` above Needs-you: "Evacuate this Mac?" `small` with its `Info` on that line · reason `caption` beneath · `sm` `quiet` "Plan ⌥⌘E" · `sm` `quiet` "Snooze 30m ⌥⇧⌘E" (the router carries the chord while the banner shows; the palette lists "Snooze evacuate offer") · `close` ("Dismiss  esc": ⎋ reaches the banner once no toast, filter or selection claims it); "Moves take a few minutes and need it awake" is the `Info`. The Evacuate sheet loads its dry-run plan through `cli.run`, so nothing toasts behind it. Toasts per §3.14; the Dock badge is open decisions + blocked units, "!" when a host is unhealthy; notifications unchanged in policy with titles shortened to "<unit> · <host>".

### 6.10 Settings window (⌘,)

720 wide, 480–800 tall (the rail and the pane's scroll view take the window's height). Left rail 180 pt, `sidebar`: General ⌘1 · Appearance ⌘2 · Hosts ⌘3 · Models ⌘4 · Framework ⌘5 · About ⌘6 as 32 h rows (selected `active` + accent bar). Right: `canvas`, 24 pt padding, pane title `title`, hairline, then rows: label column 180 pt `small` `text2` right-aligned, control column fills and never widens the pane (previews assert it); an `Info` after any label that needs explanation. Host › Models… opens this window on Models; there is no host-defaults sheet.

- **General**: CLI — `mono` path + version, `sm` `secondary` "Reinstall" (`Info` "Airship bundles its own copy of the CLI and installs it to ~/.airship/bin"); "Advanced ›" disclosure with the path override field. "Open at login" `ASwitch`. "Hold ⌘Q to quit" `ASwitch` + `Info` (on by default, §3.19). "Host tmux from Airship" `ASwitch` + `Info` ("Stops repeated macOS privacy prompts by making Airship the process that owns the tmux server") + `caption` status "hosted by app" / "switches when the server next starts". Notifications: state `caption` + `sm` `secondary` "Enable" / "Open System Settings". "Files written outside ~/.airship" disclosure with `mono` paths.
- **Appearance**: every row `stacked` (label above its control at the pane's left edge; one pane never mixes a stacked row with the label column), 20 pt apart. Theme `ASegmented` System · Light · Dark (⌃⌘1–3 anywhere). App icon picker (§4.4), the well spanning the pane, with one `Info` on the label ("Dock, ⌘-Tab and window icon while Airship runs. Finder and Launchpad keep the default…"). Terminal font size stepper 8–28 (same store as ⌘+/−). "Reduce Motion" row showing "On · from System" / "Off · from System" with an `Info`.
- **Hosts**: a table: Host · SSH · Permissions · Status · Version, 32 h rows with hairlines; hover reveals `more` (Permissions…, Update, Doctor, ─, Remove…). Status cell: dot + "reporting" `okFg` / "stale" `warnFg` / "unreachable" `badFg`. `md` `secondary` "Add…" beneath.
- **Models**: scope `ASegmented` "All hosts" / "Host ⌄"; a 2 × 4 grid (Claude, Codex × Orchestrator, Lane, Agent, Default): model `APopup`, effort `ASegmented`, "Refresh at [70 %  = 700K]" with `Info` (the unit and the computed limit are trailing captions inside the field; "auto" and absolute counts show no "%"); warnings inline `warnFg`. Saves on commit with `okFg` "Saved" for 2 s; no save button. Footer `caption` "Applies to new units" + `Info`.
- **Framework**: active framework `APopup`; settings rows generated from `framework describe` (switch / popup / number / text) with humanised labels (`Fmt.humanize`: the namespace goes, underscores become spaces, sentence case — `review.max_files` → "Max files") and the description plus the raw key as `Info`; a "Checks" row holding `sm` `secondary` "Validate" → `CheckList` inline.
- **About**: the stacked `BrandLockup` (§4.2), "Airship 1.0.0 · CLI 1.0.0", "Built by Marker.", `link`s "Licenses" and "Third-party notices" opening a `wide` sheet in `monoCaption`.

### 6.11 Menu bar

- **Airship**: About · Settings… ⌘, · Services · Hide ⌘H · Hide Others ⌥⌘H · Quit ⌘Q (the key is held to quit, §3.19; a click quits at once).
- **File**: New Agent ⌥⌘N · New Orchestrator ⇧⌘N · New Lane ⌃⌘N · ─ · Add Machine… ⌥⇧⌘N · ─ · Close ⌘W · Close Window ⇧⌘W.
- **Edit**: standard, with one Undo item ⌘Z: it reads "Undo Permission Change" and undoes the last permission change for 30 s while no field is focused, and is plain "Undo" (the field's own) otherwise; Redo ⇧⌘Z; Copy Command ⇧⌘C.
- **Unit**: Open Terminal ⌘O (⏎ in the list) · Send Message… ⌘⏎ · Details ⌘I (Space in the list) · Model & Context… ⌥⌘, · Refresh Context ⌥⌘R · Auto Nudges ⌥⌘A (check mark when on) · Restart ⌃⌘R · Rename… ⇧⌘R · Move… ⇧⌘M · Move To › · Copy Name ⌘C · ─ · Stop ⌃⌘. · Close to History ⌘⌫. Open Terminal and Details carry a `menuChord` (the ⌘ equivalent the menu bar binds while the list keeps ⏎ and Space); Copy Name is router-scoped (Edit › Copy owns ⌘C in the menu bar), so it is the one item without a key equivalent.
- **Host**: Permissions… ⌥⌘P · Models… ⌥⇧⌘, · Doctor ⇧⌘D · Reap Finished Lanes ⌥⌘⌫ · ─ · Evacuate… ⌥⌘E · Remove….
- **Needs You**: Accept ⌘⏎ (router-scoped: Send Message owns the menu equivalent) · Accept All ⇧⌘A · Next ⌥⌘J · Previous ⌥⇧⌘J.
- **Go**: Search ⌘K · Filter ⌘F · Focus List ⌥⌘← · Focus Terminal ⌥⌘→ · Next Unit ⌥⌘↓ · Previous Unit ⌥⌘↑ · Unit 1–9 ⌘1–9 · Host 1–7 ⌥⌘1–7.
- **View**: Appearance › System ⌃⌘1 / Light ⌃⌘2 / Dark ⌃⌘3 · Show Terminal ⌃⌘T · Show Explorer ⇧⌘E · Reconnect ⌘R · Bigger ⌘= · Smaller ⌘− · Actual Size ⌘0 · ─ · Enter Full Screen ⌃⌘F.
- **Window**: Minimize ⌘M · Zoom · ─ · Settings… ⌘, (standard list).
- **Help**: Keyboard Shortcuts ⌘/ · Take the Tour ⌘T · Airship Help (airship.party/docs).

Unit, Host and Needs You menus act on the selected row (or the open terminal's unit) and are disabled otherwise.

---

## 7. Onboarding

Goal: downloaded DMG → first running agent in three clicks when Python and a logged-in runtime are present; every missing piece is one click or one copyable command away; nothing explained twice.

### 7.1 Rules

- One screen, not five. The five first-run states of `app.md` §4 become one Setup screen with a live checklist. The user never sees a sequence of distinct screens.
- The app bundles `airship.pyz`, `SHA256SUMS` and `install.sh` built from the same commit in `Contents/Resources/cli/` (staged by `build.sh`; release CI builds the zipapp first; the app's `MIN_CLI` equals the bundled version). "Install" runs `/bin/sh <Resources>/cli/install.sh --from <Resources>/cli --no-init` with `AIRSHIP_CLIENT=app` through `Shell.run` (120 s timeout). The app never writes `~/.airship` itself.
- Detection is read-only and silent: `doctor --json`, `runtimes ls --json`, `version --json`; repeated on "Check again", after each step, when the window regains focus, and every 10 s while a runtime row is pending.
- Permissions are one line with an `Info`; the default is Asks first and is not a choice on this screen.

### 7.2 The screen

Replaces the list content (header and footer hidden); max width 400, top inset 40, left-aligned.

```
▬  (mark 24)
Set up this Mac                                  display
Two steps, then your first agent.                small text2

✓  Python 3.12                /opt/homebrew/bin/python3.12
○  airship CLI                not installed              [Install]
○  tmux 3.2+                  not found          ⓘ      [Copy fix]
○  Claude Code                installed · sign in         [Copy]
✓  Codex                      installed · signed in

[ Install and set up                        ⌘⏎ ]  lg primary
[ Check again  ⌘R ]                               md quiet
› Files written outside ~/.airship                caption text3 (after setup)
```

Rows 28 h: `CheckMark` at x = 0 (`✓` ok, `○` `text4` pending, arc while running, `×` fail), name `body`, then three fixed columns so every status shares one right edge regardless of what follows it: the status `monoCaption` `text3` right-aligned (it takes what is left and falls back to its short form), an 18 pt `sm` `Info` slot and a 72 pt action slot, both reserved with a clear placeholder even when empty (a framed `EmptyView` lays out as nothing). Row actions only copy or open something (Copy fix · Copy · Get Python); installing and updating belong to the primary alone, never to a second button on the row.

1. **Python 3.12+** — the installer's probe order, run by the app. Fail: "not found", `sm` `secondary` "Get Python" opening python.org/downloads, `Info` with `brew install python@3.12` and "Airship is a stdlib Python zipapp; the installer pins the interpreter it finds". The primary is disabled until this passes; its tooltip says why.
2. **airship CLI** — present and `version --json` schema ok. "0.9.2 · needs 1.0" when the bundle is newer; the primary reads "Update and set up" (same installer over it).
3. **tmux 3.2+** — from doctor; fail shows the check's remedy in the `Info` and "Copy fix"; the primary is disabled and says why inline beneath it ("Install tmux first") next to a `link` "Open Terminal", so the copied command has somewhere to go. The Python row's failure shows the same inline reason and link.
4. **Claude Code** / 5. **Codex** — from `runtimes ls` (`installed`, `logged_in`, `remedy`): "installed · signed in" (`✓`); "installed · sign in" (`○`, `sm` "Copy" copies the runtime's login command from `remedy`; `Info` "Run it once in Terminal · Airship re-checks when you come back"); "not detected" (`○`, `Info` with the install command from `remedy`). Neither is required: with one installed the primary stays enabled; with none it reads "Set up anyway" and the empty state afterwards leads with the tour.

The primary does everything still needed, in order: install CLI → `init` → `server rehost app` (on by default; the toggle lives in Settings → General) → re-check → dismiss. While running the button shows the arc and rows flip `○ → arc → ✓` live. Failure stops at the failing row with an `ErrorBlock` beneath it (installer's last stderr line, "Copy log", "Try again"; tailored hints for Python, permission denied on `~/.airship`, and quarantine on the pyz with the `xattr` command). "Check again" is always available; `init` is idempotent.

After setup the screen becomes the normal list with the "Nothing running" `EmptyBlock` (§6.7): **New agent** opens the New sheet prefilled with the first signed-in runtime and the home folder, ⌘⏎ starts it and its terminal opens. Clicks: "Install and set up" · "New agent" · "Start". Three.

### 7.3 Degraded and returning paths

- CLI too old: the primary becomes "Update and set up"; init done but tmux missing: only row 3 fails, the primary is disabled with "Install tmux first" inline (and as its tooltip) plus "Open Terminal".
- No runtime: setup completes; the empty state's primary is "Take the tour".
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
| ⌘N | New (last-used type; cycles the segment while the sheet is open) |
| ⇧⌘N / ⌃⌘N / ⌥⌘N | New orchestrator / lane / agent |
| ⌥⇧⌘N | Add machine… |
| ⌘F | Filter the list (field slides in under the header; ⎋ clears) |
| ⌘R | Reconnect terminal; refresh the status feed; re-run a sheet's check |
| ⌘W | Close the terminal pane; with none open, close the window |
| ⇧⌘W | Close the window |
| ⌃⌘T | Show / hide the terminal pane (reopens the last unit) |
| ⇧⌘E | Show / hide the Explorer (while a terminal is open; ⌘E is Use Selection for Find) |
| ⌥⌘← / ⌥⌘→ | Focus the list / the terminal |
| ⌘1–⌘9 | Open unit n's terminal |
| ⌥⌘1–⌥⌘7 | Jump to host section n (⌥⌘8 is Zoom) |
| ⌥⌘↑ / ⌥⌘↓ | Previous / next unit (opens its terminal when one is open) |
| ⌥⌘J / ⌥⇧⌘J | Next / previous Needs-you item |
| ⇧⌘A | Accept all recommendations (two-step) |
| ⌘Z | Undo the last permission change (30 s; only when no field is focused; the toast's Undo carries the cap) |
| ⇧⌘C | Copy the command offered by a toast, error block or check row |
| ⌘= / ⌘− / ⌘0 | Terminal font bigger / smaller / reset (terminal focused) |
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
| 1–9 | Choose option n on the focused decision or dialog card |
| ⌥⌘, | Model & context… |
| ⌥⌘R | Refresh context |
| ⌥⌘A | Auto nudges on / off |
| ⌃⌘R | Restart |
| ⇧⌘R | Rename… |
| ⇧⌘M | Move to… (host picker; ⏎ opens the move sheet) |
| ⌘C | Copy the row's name (`host:unit`) |
| ⌃⌘. | Stop (inline confirm; ⏎ or ⌃⌘. again confirms; ⎋ or ⌘. disarms) |
| ⌘⌫ | Close to history (unit) · Forget (history) — inline confirm |
| ⌥⌘P | Permissions… (selected host, or the current unit's host) |
| ⌥⇧⌘, | Models… (host) |
| ⇧⌘D | Doctor (host) |
| ⌥⌘⌫ | Reap finished lanes (host) |
| ⌥⌘E | Evacuate… (host) |

Remove host and Forget-all have no key by design; they are in menus and the palette.

**Terminal focused**: ⌘C / ⌘V copy (OSC 52 for remote) / paste; ⌘K, ⌘W, ⌘R, ⌘= ⌘− ⌘0 and the global table; everything else goes to the agent, including ⌘. (the terminal's interrupt, never routed to an app action).

**Sheets, palette, Settings**

| Keys | Action |
|---|---|
| ⎋ / ⌘. | Cancel; close the palette |
| ⏎ / ⌘⏎ | Primary (⌘⏎ when a text area is focused) |
| ⌘1–⌘4 | Segment in the owning sheet (New: type; Move: when; Appearance: theme); the range is the segment limit |
| ⌘1–⌘6 | Settings panes (Settings window only) |
| Tab / ⇧Tab | Field order |
| ← → · 1–4 | Segmented control when focused |
| ← → · Space | Icon picker move / apply |
| ↑ ↓ · ⌘↑ ⌘↓ · ⏎ · ⌘⏎ | Palette move · jump · run · run and keep open |
| ⌘R | Check again (Move, Add machine, Setup) |
| ⌥⇧⌘C | Copy report (Doctor sheet; ⇧⌘C stays with a row's Copy fix) |

### 8.4 Conflict audit

Reserved and never bound:

- **System**: ⌘. (Cancel in every dialog, Terminal's interrupt, Xcode's stop: in Airship it only ever cancels, like ⎋), ⌘Space, ⌥⌘Space, ⌘Tab, ⌘`, ⌃↑ ⌃↓ ⌃← ⌃→, ⌃⌘F, ⌃⌘Q, ⌃⌘D, ⌃⌘Space, ⌥⌘Esc, ⌥⌘D (Dock), ⌥⌘H, ⌥⌘M (Minimize All), ⌥⌘T (Show/Hide Toolbar), ⌘H, ⌘M, ⌘Q, ⇧⌘Q, ⇧⌘3/4/5/6, ⇧⌘/ (Help search), ⌥⌘8 (Zoom), ⌥⌘I (Inspector in some setups), fn/globe, F-keys.
- **Text editing** (never routed while a field is first responder): ⌘←→↑↓, ⌥←→, ⌥↑↓ (paragraph), ⌥⌫, ⌘⌫, ⌃A/E/K/N/P/B/F/D/H/T/O/Y/L/V, ⌘A/Z/⇧Z/X/C/V, ⌥⌘C/V (Copy/Paste Style), ⌥⇧⌘V (Paste and Match Style), ⌘E, ⌘G, ⌘J (Jump to Selection), ⌘; ⇧⌘: (Spelling), ⇧⌘T (Fonts), ⌘B/U (Bold/Underline, kept reserved although the app has no rich text). ⌘I is not reserved: with no Format menu or rich-text view there is no Italic to lose, and it is the conventional Get Info key, so Unit › Details binds it (§6.11).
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
| ⌘0 | terminal font reset vs any list use | terminal only; nothing else binds ⌘0 |
| ⌘1–9 vs ⌘1–6 in Settings | different windows | no overlap; Settings owns them only while key |
| ⌘Z | text undo | one Edit › Undo item: the field wins while focused; otherwise it undoes the permission change |
| ⌘F, ⌘W, ⌘R | standard find / close / reload | semantics preserved |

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
| Settings → Models | "Roster unavailable" + Retry | skeleton cells | inline `warnFg` | "updates when reachable" |
| CheckList | "All N checks passed" | — | — | — |
| Setup | — | arc on the running row | `ErrorBlock` under the failing row | — |

---

## 10. Implementation notes and tests

- Files: `DesignSystem/` (§3, including `AppIconManager.swift` and `AppIconPicker.swift`), `Icon/Mark.swift` (symlinked as `DesignSystem/BrandMark.swift`), `Icon/render.swift`, `Resources/AppIcons/`, `brand/`, `Resources/cli/{airship.pyz,SHA256SUMS,install.sh}` staged by `build.sh` from `dist/`, `Setup.swift` (replaces `Onboarding.swift`), a `Settings` scene with `AppearancePane`.
- Appearance: `UserDefaults("appearance")` ∈ {system, light, dark} → `NSApp.appearance = nil | .aqua | .darkAqua`, applied before the first window; `AIRSHIP_APPEARANCE` overrides it in previews; the terminal theme follows.
- Selection model: one `PanelSelection` owned by `ShellState.shared.panel`; `ShellState.selection: RowID?` is a view of it (`RowID.key` round-trips to the rows' string ids), so the rows, the router and the menu bar move and read the same selection. `KeyRouter` owns ↑↓ ⌘↑ ⌘↓ and checks `window.firstResponder` and the focused row before routing action keys; the terminal and text fields never see list keys. Previews: `main-selected` plays ↓ ↓ through the router and must differ from `main`.
- `KeyRouter` holds the single `[Shortcut: Action]` table; menus, context menus, palette caps, tooltips and the ⌘/ sheet are generated from it.
- Identifiers: bundle id `party.airship.app`; every reverse-DNS label derives from it (`party.airship.app.tmux`).
- Previews: `AIRSHIP_SETUP=<row>`, `AIRSHIP_ICON=<id>`, `AIRSHIP_APPEARANCE`, `AIRSHIP_WIDTH`.
- Tests: `PaletteTests` asserts every pair in §2.1; `DesignSystemTests` greps `app/Sources` and fails on `.bordered`, `.borderedProminent`, `.borderless`, `.link`, `.roundedBorder`, `Picker(`, `Toggle(`, `DisclosureGroup(`, `ProgressView(`, `.alert(`, `Image(systemName:` outside `DesignSystem/` (a `Toggle` inside a native context menu in `PanelKeys.swift` is AppKit's check-mark item and is allowed), and fails on any raw `Button` outside `DesignSystem/` except the menu bar, native context-menu items and `ShortcutKey`; `ShellShortcutTests` asserts the table has no duplicate keys per scope, no duplicate menu equivalents, none from §8.4, the audit's resolutions and a key for every action; `Tests/test_menu.py` runs `AIRSHIP_DUMP_MENU=1` against the built binary; previews fail on `LayoutAssert` violations (a Settings control wider than its column) and when Settings is not 720 wide; an icon test loads all six `Resources/AppIcons/*.icns` and asserts that applying one never touches the bundle (§4.4 explains why Finder keeps the default).
- Acceptance: every screen in §6 and §7 rendered light and dark at 360×480, 440×760, 1040×760 and 1440×1000 with the synthetic fixtures — no clipped text, no horizontal scroll, no stock control, no SF Symbol, no emoji; the fresh-machine run (throwaway `HOME`, Python present) reaches a terminal in three clicks; the icon picker survives relaunch.

---

## 11. Edits to `docs/spec/app.md`

1. §3: text sizes and the borders sentence → §2 and §5 here; minimum sizes per §5.1.
2. §4: the five-state table → the Setup screen (§7); the README install command → the bundled installer; Python and runtime rows added.
3. §6.1: chips cap (one row + "+N"); number overlay on ⌘, not ⌃; context menu with shortcuts. §6.3: compact Needs-you rows and the "Accept" label. §9.4: strip copy per §6.3 here; "Bring back" is a sheet.
4. §7: "lock symbol / shield symbol" → `PermissionMark`; "What can go wrong" and flags → `Info`; the toast gains ⌘Z.
5. §9.2: the Move sheet layout (CARRIES / LEAVES / PLAN).
6. §13: the whole table → §8 here (⌃1–9, ⌥↑↓, ⌃⇧↑↓ removed) and the one-table discoverability rule.
7. §15: Settings is a window with a rail; new Appearance pane; Models saves on commit.
8. §16: `build.sh` stages `Resources/cli/`; bundle id default `party.airship.app`; the tmux LaunchAgent label is `party.airship.app.tmux`.
9. §17: replaced by §2.1 and §4 here.
10. §18: `AIRSHIP_SETUP` replaces `AIRSHIP_FIRSTRUN`; add `AIRSHIP_ICON`, `AIRSHIP_WIDTH`.
11. §19: `Palette.swift` → `DesignSystem/Tokens.swift`; list the new files; `Onboarding.swift` → `Setup.swift`; `Icon/mark.svg` deleted, `Icon/Mark.swift` added, `Icon/render.swift` compiled with it.
12. `cli.md`: `airship --version` accepted alongside `version`; `doctor` text output formats values and shows remedies only on non-pass checks. `config.md`: LaunchAgent labels follow the bundle id.
13. `app/AGENTS.md`: the icon paragraph → the Apex mark, `Icon/Mark.swift` and the `render.swift` command; add the no-stock-control rule and the grep test.
