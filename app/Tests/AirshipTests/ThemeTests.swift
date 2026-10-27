import XCTest
@testable import Airship

final class ThemeTests: XCTestCase {
    func testCuratedPalettesAreCompleteAndReadable() {
        XCTAssertEqual(AppThemes.all.count, 10)
        XCTAssertEqual(Set(AppThemes.all.map(\.id)).count, 10)
        for theme in AppThemes.all {
            XCTAssertEqual(Set(theme.chrome.keys), Set(P.tokens.map(\.name)), theme.id)
            XCTAssertEqual(theme.terminal.ansi.count, 16, theme.id)
            for foreground in ["text", "text2", "text3", "accent", "accentText", "okFg", "warnFg", "badFg"] {
                for background in ["canvas", "sidebar", "surface", "hover", "inset", "active"] {
                    XCTAssertGreaterThanOrEqual(P.contrast(theme.chrome[foreground]!, theme.chrome[background]!), 4.5,
                                                "\(theme.id): \(foreground) on \(background)")
                }
            }
            for background in ["accent", "accentHover", "accentActive"] {
                XCTAssertGreaterThanOrEqual(P.contrast(theme.chrome["onAccent"]!, theme.chrome[background]!), 4.5, theme.id)
            }
            // Chrome attention remains amber; decorative accents never enter the orange family.
            let attention = theme.chrome["warnFg"]!, accent = theme.chrome["accent"]!
            XCTAssertGreaterThan((attention >> 16) & 255, attention & 255, theme.id)
            XCTAssertTrue((accent & 255) > ((accent >> 16) & 255) || ((accent >> 8) & 255) > ((accent >> 16) & 255), theme.id)
        }
        XCTAssertEqual(AppThemes.all.filter { $0.gradient != nil }.map(\.id), ["cyber-wave"])
    }

    func testSyncPairsFallbackAndEnvironmentOverride() {
        let suite = "airship.tests.themes.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let fresh = ThemeState(defaults: defaults, env: [:])
        XCTAssertEqual(fresh.selection, "airship-dark")
        defaults.set("sync", forKey: ThemeState.key)
        let sync = ThemeState(defaults: defaults, env: [:])
        XCTAssertEqual(sync.resolved(dark: false).id, "airship-light")
        XCTAssertEqual(sync.resolved(dark: true).id, "airship-dark")
        defaults.set("fjord", forKey: "darkTheme")
        let pair = ThemeState(defaults: defaults, env: [:])
        XCTAssertEqual(pair.resolved(dark: true).id, "fjord")
        defaults.set("missing", forKey: "lightTheme")
        XCTAssertEqual(ThemeState(defaults: defaults, env: [:]).resolved(dark: false).id, "airship-light")
        defaults.set("cyber-wave", forKey: ThemeState.key)
        XCTAssertEqual(ThemeState(defaults: defaults, env: ["AIRSHIP_PREVIEW": "1"]).selection, "airship-dark")
        let explicit = ThemeState(defaults: defaults, env: ["AIRSHIP_THEME": "cyber-wave"])
        XCTAssertEqual(explicit.resolved(dark: false).id, "cyber-wave")
        XCTAssertEqual(explicit.resolved(dark: true).id, "cyber-wave")
    }

    @MainActor func testEveryThemeHasInboxAndTerminalPreviews() {
        let screens = Set(PreviewWindow.screens.map(\.name))
        for theme in AppThemes.all {
            XCTAssertTrue(screens.contains("theme-\(theme.id)-main"))
            XCTAssertTrue(screens.contains("theme-\(theme.id)-terminal"))
        }
        for name in ["controls-states", "main-collapsed", "main-hover", "palette-themes"] { XCTAssertTrue(screens.contains(name)) }
    }
}
