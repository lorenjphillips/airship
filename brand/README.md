# airship brand

The mark is **Apex**: a solid capital A whose apex is lifted clear of the legs by one horizontal cut. It reads as an A, as a peak with something riding just above it, and as lift-off. It is not a ship, balloon, plane or cloud, and it never becomes one. The wordmark is a hand-drawn geometric lowercase "airship" with flat terminals and square, lifted i-dots that rhyme with the lifted apex.

Every file here is hand-authored vector. The geometry table that produces the mark's paths is also the one in `app/Icon/Mark.swift`, which draws the mark in the app and renders the app icons; the two render pixel-identically. Do not redraw the mark from a PNG, trace it, or "fix" the asymmetry of the cut.

## Files

| File | Use |
|---|---|
| `mark.svg` / `mark-dark.svg` | The mark on light / dark surfaces. 24-unit canvas; the shape is 21.2 × 19 units. |
| `mark-small.svg` / `mark-small-dark.svg` | Below 20 px: a wider cut and sturdier legs so the apex, the cut and the crossbar survive as three distinct rows at 16 px. |
| `wordmark.svg` / `wordmark-dark.svg` | "airship", baseline-aligned paths, no font dependency. |
| `lockup.svg` / `lockup-dark.svg` | Horizontal lockup: mark on the baseline at 16 units tall beside the wordmark (ascender 14), gap 5.2 units. |
| `lockup-stacked.svg` / `lockup-stacked-dark.svg` | Centred stack for About screens, DMG backgrounds and social cards: mark 26 units, gap 7. |
| `favicon.svg` | The Ink tile (radius 14/64) with the small-variant mark in paper. Works on any page background. |
| `mark-512.png` | The mark at 512 px, ink on transparent, for places that cannot take SVG. |

Light-surface files use ink `#17171B`; dark-surface files use paper `#F5F5F7`. Swap `fill`/`stroke` to `currentColor` when embedding inline.

## The mark

Geometry on a 24 × 24 grid, origin top-left, y down:

| Element | Value |
|---|---|
| Apex point | (12, 2); baseline y = 21; half-width at the baseline 10.6 |
| The cut | y 8.2 → 10.4 (standard); 7.6 → 10.8 (small) |
| Legs | 5.5 units wide (standard); 6 (small); inner edges meet at y ≈ 11.9, so the band between the cut and the notch is the A's crossbar |
| Corner radii | apex 1.9 · baseline 1.3 · inner notch 0.8 (small 1.0) · the four corners on the cut 0.3 (small 0) · inner baseline 0.5 |
| Bounding box | 21.2 × 19 units, centred on x = 12 and lifted 0.5 unit above the canvas centre so the triangle sits optically centred |

Variants: **standard**; **small** (at or below 20 px / 16 pt); **outline** (the same shapes stroked at 1.5 units with round joins, used only by the Blueprint app icon).

Rules:

- One colour. Ink on light, paper on dark, or the UI's primary text colour in app chrome. The mark may be set in the accent (`#4A58D8`) only when it stands alone, never inside the lockup.
- Clear space: a quarter of the mark's height on every side. Nothing enters it, including the wordmark in custom lockups.
- Minimum sizes: 12 pt in app chrome (small variant), 16 px as a favicon tile, 24 px standalone on print or web.
- Never rotate, skew, add a gradient, a stroke around the filled mark, a shadow outside the app icon, or close the cut.
- Never pair it with a literal airship, balloon, propeller, cloud or sky illustration.

## The wordmark

Lowercase, geometric, monoline: x-height 10, ascender 14, descender 4, stroke 2.5, flat terminals, single-storey a, round bowls, and square i-dots (2.5 × 2.5, radius 0.5) floating 1.7 units above the x-height. Letter gaps are tuned by eye (2.2 between stems, 0.7 after the r's open arm, 1.9 after the s); do not re-space it mechanically. It is always lowercase and never set in the accent.

In running UI and prose the product name is set in the interface typeface (SF Pro in the app, the page's body font on the web) as "airship" in lowercase; the drawn wordmark is for brand surfaces: the site header, README banners, the DMG, About, social cards.

## Lockups

- Horizontal (`lockup.svg`): the mark's baseline sits on the wordmark's baseline; mark height = ascender + 2 units; gap 5.2 units (≈ half the x-height). Use at 20 px of x-height or more.
- Stacked (`lockup-stacked.svg`): mark centred above the wordmark; use from 96 px wide.
- Do not build other lockups; place the mark alone where neither fits.

## App icon

The macOS icon is the mark in paper on the Ink tile (gradient `#1C1C23` → `#0E0E12`, a 1 px inner highlight, a soft shadow under the mark) on Apple's 1024 grid with an 824 px continuous-corner tile. `app/Icon/render.swift` renders it and the alternate tiles (Paper, Graphite, Indigo, Dusk, Blueprint); see `docs/design/system.md` §4.3–4.4. The 16 and 32 px reps are hand-set pixel grids (a 1 → 3 px apex over a one-pixel cut, 2–3 px legs), not the scaled geometry; the grids live in `render.swift` beside the tiles. Dusk's warm colour appears nowhere else in the brand.

## Colours

| Name | Hex | Use |
|---|---|---|
| Ink | `#17171B` | the mark and wordmark on light surfaces; the default tile's darkest stop is `#0E0E12` |
| Paper | `#F5F5F7` | the mark and wordmark on dark surfaces |
| Accent | `#4A58D8` (light) / `#7C88F4` (dark) | the product's single accent; the mark alone may use it |

## Exploration record

Eight directions were drawn and reviewed at 1024, 32 and 16 px on light and dark before choosing Apex: stacked bars widening downward ("strata"), a chevron with a floating bar, three stepped bars, a ring with a bar above, a solid roof with a pill above, a cradle with a pill above, two offset bars, and an A with a floating crossbar. The split A won on silhouette, legibility at 16 px, and on meaning that survives without explanation. The exploration lives only in the design history; no alternate mark is kept here on purpose.
