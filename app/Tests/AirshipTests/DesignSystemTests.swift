import XCTest
import SwiftUI
@testable import Airship

final class DesignSystemTests: XCTestCase {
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
        XCTAssertEqual(Appearance.stored(defaults: defaults, env: [:]), .dark)
        defaults.set("dark", forKey: Appearance.key)
        XCTAssertEqual(Appearance.stored(defaults: defaults, env: [:]), .dark)
        XCTAssertEqual(Appearance.stored(defaults: defaults, env: ["AIRSHIP_APPEARANCE": "light"]), .light)
        XCTAssertEqual(Appearance.stored(defaults: defaults, env: ["AIRSHIP_APPEARANCE": "bogus"]), .dark)
        XCTAssertNil(Appearance.system.nsAppearance)
        XCTAssertEqual(Appearance.light.nsAppearance?.name, .aqua)
        XCTAssertEqual(Appearance.dark.nsAppearance?.name, .darkAqua)
        XCTAssertEqual(Appearance.allCases.map(\.label), ["System", "Light", "Dark"])
    }

    @MainActor func testPreviewScreensAreUniqueAndHonourOverrides() {
        let names = PreviewWindow.screens.map(\.name)
        XCTAssertEqual(Set(names).count, names.count, "duplicate preview screen names")
        XCTAssertEqual(PreviewWindow.requestedScreen(env: ["AIRSHIP_PREVIEW_SCREEN": "empty"]), "empty")
        XCTAssertEqual(PreviewWindow.requestedScreen(env: ["AIRSHIP_PERMSHEET": "box-b"]), "permissions")
        XCTAssertEqual(PreviewWindow.requestedScreen(env: ["AIRSHIP_TERM": "1"]), "terminal")
        XCTAssertEqual(PreviewWindow.requestedScreen(env: [:]), "main")
        XCTAssertEqual(PreviewWindow.windowSize(for: .window, size: .small, env: [:]), CGSize(width: 820, height: 540))
        XCTAssertEqual(PreviewWindow.windowSize(for: .window, size: .large, env: [:]), CGSize(width: 1440, height: 1000))
        XCTAssertEqual(PreviewWindow.windowSize(for: .window, size: .large, env: ["AIRSHIP_WIDTH": "900"]), CGSize(width: 900, height: 1000))
        XCTAssertEqual(PreviewWindow.windowSize(for: .sheet(.standard), size: .small, env: [:]), CGSize(width: 820, height: 540))
        XCTAssertEqual(PreviewWindow.windowSize(for: .sheet(.standard), size: .large, env: [:]), CGSize(width: 1440, height: 1000))
        XCTAssertEqual(PreviewWindow.windowSize(for: .settings, size: .small, env: [:]), CGSize(width: 720, height: 480))
        XCTAssertEqual(PreviewWindow.windowSize(for: .settings, size: .large, env: [:]), CGSize(width: 720, height: 800))
    }

    func testShellUsesNativeChrome() throws {
        let sources = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("Sources/Airship")
        func read(_ name: String) throws -> String { try String(contentsOf: sources.appendingPathComponent(name), encoding: .utf8) }
        let app = try read("AirshipApp.swift"), sidebar = try read("Sidebar.swift")
        XCTAssertTrue(app.contains("NavigationSplitView(") && app.contains("SidebarCommands()") && app.contains("SidebarView(filterFocus:"), "the window is a NavigationSplitView with the system sidebar commands and the sidebar filter")
        XCTAssertFalse(app.contains(".hiddenTitleBar"), "the window keeps its title bar and toolbar")
        XCTAssertTrue(sidebar.contains("List(selection:") && sidebar.contains(".listStyle(.sidebar)"), "the sidebar is a source list")
        let files = try FileManager.default.subpathsOfDirectory(atPath: sources.path).filter { $0.hasSuffix(".swift") }
        for file in files {
            let text = try read(file)
            XCTAssertFalse(text.contains(".alert("), "\(file): no modal alerts; confirm with a second press or a sheet")
        }
    }
}
