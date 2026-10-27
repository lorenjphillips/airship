# Synthetic previews

These images are rendered by Airship's preview environment. They contain neutral hosts and example data, with no live agents. `Terminal-dark.png` uses Ghostty's in-memory backend and starts no shell or CLI.

Render everything (every screen × light/dark × small/large) into a directory:

```sh
Preview/render-all.sh /path/to/out            # from app/; add --no-build to skip swift build
Preview/render-all.sh --screens main,permissions --sizes large /path/to/out
```

Render one screen by hand, resolving the executable with `swift build --show-bin-path`:

```sh
AIRSHIP_MOCK=1 AIRSHIP_PREVIEW=1 AIRSHIP_PREVIEW_SCREEN=main AIRSHIP_APPEARANCE=dark AIRSHIP_SIZE=default \
AIRSHIP_SNAPSHOT="$PWD/Preview/Mock-dark.png" "$(swift build --show-bin-path)/Airship"
```

`AIRSHIP_PREVIEW_LIST=1` prints the screen names; the full table and the size classes are in `../docs/spec/app.md` §18. `AIRSHIP_WIDTH` / `AIRSHIP_HEIGHT` override the size, `AIRSHIP_APPEARANCE=light|dark|system` the theme.

The window structure is native; controls and chrome use DesignSystem tokens. `--themes all` renders `main` and `terminal` for each curated theme; `--themes midnight,cyber-wave` narrows that list. `AIRSHIP_THEME=<id>` forces a theme for any screen. The manifest also includes `theme-<id>-main` and `theme-<id>-terminal`. Use `settings-appearance`, `controls-states`, `main-hover`, `main-collapsed`, `theme-live` and `palette-themes` to review the theme grid, interaction states, permissions and live Ghostty updates. See `docs/spec/app.md` §18.
