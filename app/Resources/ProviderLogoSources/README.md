# Provider marks

These vendor-owned marks identify the provider beside a model name; they do not
represent Airship branding or imply endorsement.

- OpenAI Blossom: inline SVG from https://developers.openai.com/ (viewBox `100 100 411 411`).
  Usage guidelines: https://openai.com/brand/.
- Google Antigravity one-color icon: https://antigravity.google/assets/image/brand/antigravity-icon__one-color.svg.
  Brand assets and guidelines: https://antigravity.google/press.
- Anthropic abbreviated mark: inline `logoAbbreviated` SVG from https://www.anthropic.com/.
  Trademark guidelines: https://www.anthropic.com/legal.

The original paths and proportions are preserved. The PDF assets in
`Sources/Airship/ProviderLogos` are rendered from these monochrome SVGs with AppKit
(`NSImage(contentsOf:)` in an `NSImageView`, then `dataWithPDF(inside:)`). The app
uses template rendering for legibility in light and dark themes. No remote logo
fetch occurs at runtime. Unknown/custom providers use a neutral system glyph.
