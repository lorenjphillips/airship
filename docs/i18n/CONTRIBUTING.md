# README translations

1. Treat the root [English README](../../README.md) as authoritative.
2. Copy it to `docs/i18n/README.<code>.md`, or update the existing translation.
3. Translate prose naturally; preserve product names, commands, flags, paths and fenced code verbatim.
4. Resolve relative links from this directory (`../../` reaches the repository root); reuse the shared screenshots.
5. Add the language's native name and link to every switcher, in the same order; bold only the current language.
6. Record `git hash-object README.md` in `<!-- Translated from README.md; source-blob: HASH -->` after checking the whole translation.
7. Run `cargo xtask docs --check` and `cargo xtask scrub --tree`. The docs command checks the generated CLI reference; compare the source hash manually to detect translation drift.
8. Request review from a fluent technical reader. A partial correction does not establish that the whole translation matches the current English README; retain its previous source hash until a full review.
