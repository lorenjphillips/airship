# airship brand

The mark is **Formation**: three identical upward chevrons arranged in an equilateral triangle. The modules represent independent units working together. The identity is monochrome, geometric and readable without the wordmark. The lowercase wordmark is Manrope SemiBold (600), typeset with −0.015 em tracking, custom 45° cuts on the upper corners of both i dots, and converted to filled vector outlines. The restrained cuts echo Formation without changing the font’s readable letter proportions.

## Canonical source

`app/Icon/Mark.swift` owns the geometry shared by the Mac app and iOS. `app/Icon/export.swift` exports matching web and marketing assets. Do not trace PNGs or adjust individual SVGs; regenerate from the source:

```sh
brand/generate.sh
swiftc -O app/Icon/Mark.swift app/Icon/render.swift -o app/.build/render-icon
app/.build/render-icon
swiftc -O app/Icon/Mark.swift ios/Scripts/render-icon.swift -o app/.build/render-mobile-icon
app/.build/render-mobile-icon ios/App/Assets.xcassets/AppIcon.appiconset/AppIcon.png
```

`app/Icon/generate-wordmark.sh` rebuilds the typeset wordmark from the bundled OFL font source using pinned FontTools/Brotli tooling and CoreText. The generated wordmark needs no installed font. Its outlines are true SVG paths, with no embedded bitmap.

The website and documentation project consume these assets unchanged. The generated brand kit includes the reusable files and this guide.

## Geometry

| Property | Standard | Small |
| --- | --- | --- |
| Canvas | 24 × 24 | same |
| Module width / rise | 8 / 4 | same |
| Vertical band thickness | 3.2 | 3.6 |
| Corner fillet | 0.16 | 0 |
| Horizontal center step | 5.2 | same |
| Vertical center step | 5.2 × √3 | same |
| Upper module origin | (8, 2.7) | same |
| Lower module origins | (2.8, 11.70666), (13.2, 11.70666) | same |

All diagonals are 45 degrees. Every module has the same area and contour. The 18.4-unit overall width is centered on x = 12. The canvas placement balances the triangular group's visual weight. A tiny variant uses thickness 3.8. Mac icon representations at 16 and 32 px repeat one whole-pixel module three times; see the renderer and design system for the exact pixels.

## Files

- `mark.svg`, `mark-dark.svg`: transparent standard symbol, ink or paper.
- `mark-small.svg`, `mark-small-dark.svg`: strengthened symbol for small sizes.
- `wordmark.svg`, `wordmark-dark.svg`: the lowercase typeset vector wordmark, with no font dependency.
- `lockup.svg`, `lockup-dark.svg`: horizontal symbol/name combination.
- `lockup-stacked.svg`, `lockup-stacked-dark.svg`: stacked combination.
- `favicon.svg`, `favicon.ico`: browser icons.
- `icon-{16,32,48,64,180,192,512,1024}.png`: square raster icons.
- `apple-touch-icon.png`: 180 px touch icon.
- `mark-512.png`: transparent standalone symbol.
- `social-card.svg`, `social-card.png`: 1200 × 630 social preview.
- `airship-brand-kit.zip`: downloadable identity assets and usage guide.

Mac app icons belong in `app/Resources/`: all six colour variants use Formation. The default marketing export is `app/Icon/icon-1024.png`. The iOS icon is opaque and edge-to-edge; iOS supplies its own mask.

## Use

Use one colour. Ink is `#17171B`; paper is `#F5F5F7`. Keep a quarter of the visible mark's height clear on each side. The viewBox's internal padding does not replace layout clear space. Use the small variant at 20 px and below; the packaged favicon and small Mac icons already carry their size treatment.

Never alter one module independently, tilt the group, stretch it, add a fourth unit, or close the spaces. Place the wordmark only in a supplied lockup. Keep it lowercase and neutral; an accent is allowed only for the standalone symbol. Avoid gradients within the mark, shadows in ordinary logo usage and decorative outlines. Blueprint is the sole app-icon outline treatment.

Horizontal lockups fit a 16-unit-high mark beside the wordmark with a 5.2-unit gap. The visible symbol and full wordmark share one vertical center. Use the supplied combined SVG instead of positioning a separate icon beside text. The stacked lockup uses a 26-unit-high mark with a 7-unit gap. `BrandLockup` uses the same measurements in-app.

The three path ids are `leader`, `left`, and `right`. A future loader can use a quiet sequential opacity pulse while preserving the formation; keep all three visible and provide a static Reduce Motion state. The canonical logo assets are static.

The social preview uses the approved product sentence: “Connect your machines. Unleash your agents.” The wordmark remains outlined vector typography; the supporting sentence in the editable SVG uses Helvetica/Arial, while its PNG is ready to publish.
