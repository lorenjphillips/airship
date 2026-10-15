import XCTest
import SwiftUI
@testable import Airship

/// The design system's contract (docs/design/system.md §2 and §10): contrast pairs, token completeness,
/// the appearance setting, and no stock macOS control styles inside `DesignSystem/`.
final class DesignSystemTests: XCTestCase {
    /// Every pair in §2.1, measured on the lowest-contrast surface it is drawn on, light and dark.
    func testContrastPairsFromTheSpec() {
        let pairs: [(String, String)] = [
            ("text", "sidebar"), ("text", "active"),
            ("text2", "hover"), ("text2", "inset"), ("text2", "active"),
            ("text3", "sidebar"), ("text3", "hover"), ("text3", "inset"),
            ("accentText", "hover"), ("accentText", "accentSoft"), ("accentText", "active"),
            ("accent", "hover"), ("accent", "accentSoft"),
            ("onAccent", "accent"), ("onAccent", "accentHover"),
            ("okFg", "okSoft"), ("warnFg", "warnSoft"), ("badFg", "badSoft"),
            ("okFg", "hover"), ("warnFg", "hover"), ("badFg", "hover"),
            ("onBad", "badFg"),
            ("text2", "surface"), ("text3", "surface"), ("text3", "canvas"), ("accent", "canvas"),
        ]
        for (fg, bg) in pairs {
            let f = P.token(fg), b = P.token(bg)
            XCTAssertGreaterThanOrEqual(P.contrast(f.light, b.light), 4.5, "light \(fg) on \(bg)")
            XCTAssertGreaterThanOrEqual(P.contrast(f.dark, b.dark), 4.5, "dark \(fg) on \(bg)")
        }
    }

    func testEveryTokenHasDistinctLightAndDarkValues() {
        for t in P.tokens {
            XCTAssertFalse(t.light == t.dark && t.lightAlpha == t.darkAlpha, "\(t.name) uses one value for both appearances")
        }
        XCTAssertEqual(Set(P.tokens.map(\.name)).count, P.tokens.count, "duplicate token names")
        for name in ["canvas", "sidebar", "surface", "inset", "raised", "hover", "active", "border", "borderStrong", "text", "text2", "text3", "text4",
                     "accent", "accentHover", "accentActive", "accentText", "accentSoft", "onAccent", "okFg", "okDot", "okSoft", "warnFg", "warnDot", "warnSoft",
                     "badFg", "badDot", "badSoft", "onBad", "selection", "scrim"] {
            XCTAssertEqual(P.token(name).name, name)
        }
    }

    func testHairlinesAreDeliberatelyLow() {
        for (a, b) in [("border", "sidebar"), ("border", "canvas"), ("borderStrong", "surface")] {
            let x = P.token(a), y = P.token(b)
            XCTAssertLessThan(P.contrast(x.light, y.light), 2.2, "light \(a) on \(b)")
            XCTAssertLessThan(P.contrast(x.dark, y.dark), 2.2, "dark \(a) on \(b)")
        }
    }

    func testTypeScaleIsConsistent() {
        for style in AType.allCases {
            XCTAssertGreaterThan(style.lineHeight, style.size, style.rawValue)
            XCTAssertLessThanOrEqual(style.lineHeight - style.size, 6, style.rawValue)
        }
        XCTAssertEqual(AType.display.weight, .semibold)
        XCTAssertTrue(AType.mono.isMono && AType.monoCaption.isMono)
        XCTAssertTrue(AType.micro.isUppercase)
    }

    func testSpacingUsesTheFourPointRhythm() {
        for v in [Space.gutter, Space.markCol, Space.textEdge, Space.rowH1, Space.rowH2, Space.rowH3, Space.headerH, Space.footerH, Space.hostH, Space.groupH, Space.sheetPad, Space.cardPad] {
            XCTAssertEqual(v.truncatingRemainder(dividingBy: 4), 0, "\(v) is off the 4 pt grid")
        }
        XCTAssertEqual(Space.textEdge, Space.gutter + Space.markCol + 8)
    }

    func testEveryGlyphDrawsSomething() {
        for g in Glyph.allCases {
            XCTAssertFalse(g.path(in: CGRect(x: 0, y: 0, width: 16, height: 16)).isEmpty, g.rawValue)
        }
    }

    func testKeyCapFormatting() {
        XCTAssertEqual(KeyCap.format(control: true, option: true, shift: true, key: "n"), "⌃⌥⇧⌘N")
        XCTAssertEqual(KeyCap.format(key: "k"), "⌘K")
        XCTAssertEqual(KeyCap.help("Reconnect", "⌘R"), "Reconnect  ⌘R")
        XCTAssertEqual(KeyCap.help("Reconnect", nil), "Reconnect")
        XCTAssertEqual(KeyCap.spoken("⇧⌘⏎"), "shift command return")
    }

    func testAppearanceSettingAndOverride() {
        let suite = "airship.tests.appearance.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        XCTAssertEqual(Appearance.stored(defaults: defaults, env: [:]), .system)
        defaults.set("dark", forKey: Appearance.key)
        XCTAssertEqual(Appearance.stored(defaults: defaults, env: [:]), .dark)
        XCTAssertEqual(Appearance.stored(defaults: defaults, env: ["AIRSHIP_APPEARANCE": "light"]), .light)
        XCTAssertEqual(Appearance.stored(defaults: defaults, env: ["AIRSHIP_APPEARANCE": "bogus"]), .dark)
        XCTAssertNil(Appearance.system.nsAppearance)
        XCTAssertEqual(Appearance.light.nsAppearance?.name, .aqua)
        XCTAssertEqual(Appearance.dark.nsAppearance?.name, .darkAqua)
        XCTAssertEqual(Appearance.allCases.map(\.label), ["System", "Light", "Dark"])
    }

    @MainActor func testPreviewScreensAreUniqueAndCoverTheSpec() {
        let names = PreviewWindow.screens.map(\.name)
        XCTAssertEqual(Set(names).count, names.count, "duplicate preview screen names")
        for required in ["main", "empty", "decisions", "permissions", "settings-general", "settings-appearance", "new-agent", "models-unit", "move-preflight", "move-progress", "move-failure", "terminal", "palette", "toast-error", "icon-picker", "design-system", "setup-cli", "shortcuts"] {
            XCTAssertTrue(names.contains(required), "missing preview screen \(required)")
        }
        XCTAssertEqual(PreviewWindow.requestedScreen(env: ["AIRSHIP_PREVIEW_SCREEN": "empty"]), "empty")
        XCTAssertEqual(PreviewWindow.requestedScreen(env: ["AIRSHIP_PERMSHEET": "box-b"]), "permissions")
        XCTAssertEqual(PreviewWindow.requestedScreen(env: ["AIRSHIP_TERM": "1"]), "terminal")
        XCTAssertEqual(PreviewWindow.requestedScreen(env: [:]), "main")
        XCTAssertEqual(PreviewWindow.windowSize(for: .window(wide: false), size: .small, env: [:]), CGSize(width: 360, height: 480))
        XCTAssertEqual(PreviewWindow.windowSize(for: .window(wide: true), size: .large, env: [:]), CGSize(width: 1440, height: 1000))
        XCTAssertEqual(PreviewWindow.windowSize(for: .window(wide: false), size: .large, env: ["AIRSHIP_WIDTH": "500"]), CGSize(width: 500, height: 1000))
        XCTAssertEqual(PreviewWindow.windowSize(for: .sheet(.standard), size: .small, env: [:]), CGSize(width: 360, height: 480))
        XCTAssertEqual(PreviewWindow.windowSize(for: .sheet(.standard), size: .large, env: [:]), CGSize(width: 1440, height: 1000))
        // Settings renders at both ends of its height range (§6.10), always 720 wide.
        XCTAssertEqual(PreviewWindow.windowSize(for: .settings, size: .small, env: [:]), CGSize(width: 720, height: 480))
        XCTAssertEqual(PreviewWindow.windowSize(for: .settings, size: .large, env: [:]), CGSize(width: 720, height: 800))
        XCTAssertFalse(names.contains("models-host"), "host defaults live in Settings → Models, never in a sheet")
        for required in ["main-filter", "main-selected", "checks"] { XCTAssertTrue(names.contains(required), "missing preview screen \(required)") }
    }

    /// Every button comes from the design system (`AButton`, `AIconButton`, `AConfirm`, `APill`, `APopup`,
    /// `AMenuButton`); a raw `Button` outside `DesignSystem/` is allowed only where SwiftUI needs one to route a
    /// menu item or a key: the menu bar, native context-menu items and `ShortcutKey`.
    func testNoRawButtonsOutsideTheDesignSystem() throws {
        let sources = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("Sources/Airship")
        let allowed: Set<String> = ["AirshipApp.swift", "PanelKeys.swift"]
        let files = try FileManager.default.subpathsOfDirectory(atPath: sources.path).filter { $0.hasSuffix(".swift") && !$0.hasPrefix("DesignSystem/") }
        let raw = try NSRegularExpression(pattern: "(?<![A-Za-z])Button\\s*[({]")
        for file in files where !allowed.contains((file as NSString).lastPathComponent) {
            let text = try String(contentsOf: sources.appendingPathComponent(file), encoding: .utf8)
            let hits = raw.numberOfMatches(in: text, range: NSRange(text.startIndex..., in: text))
            XCTAssertEqual(hits, 0, "\(file) uses a raw Button; route it through the design system")
        }
    }

    func testNoStockControls() throws {
        let sources = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("Sources/Airship")
        let patterns = [#"\.(bordered|borderedProminent|borderless|roundedBorder)\b"#,
                        #"\b(Picker|Toggle|DisclosureGroup|ProgressView)\s*\("#,
                        #"\.alert\s*\("#, #"Image\s*\(systemName:"#]
        let files = try FileManager.default.subpathsOfDirectory(atPath: sources.path).filter { $0.hasSuffix(".swift") }
        XCTAssertFalse(files.isEmpty)
        for file in files {
            var text = try String(contentsOf: sources.appendingPathComponent(file), encoding: .utf8)
            if file == "PanelKeys.swift" {
                // A native context menu's checked item uses AppKit's check mark.
                text = text.replacingOccurrences(of: "Toggle(isOn:", with: "NativeMenuCheck(isOn:")
            }
            for pattern in patterns {
                let regex = try NSRegularExpression(pattern: pattern)
                XCTAssertEqual(regex.numberOfMatches(in: text, range: NSRange(text.startIndex..., in: text)), 0, "\(file) uses a stock control: \(pattern)")
            }
        }
    }
}
