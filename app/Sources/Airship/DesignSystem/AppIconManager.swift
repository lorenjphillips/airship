import AppKit
import SwiftUI

/// One alternate app icon (docs/design/system.md §4.4). Tiles are rendered by `Icon/render.swift` into
/// `Resources/AppIcons/<id>.icns` (16–1024 reps, used at runtime) and `<id>.png` (1024, for docs).
struct AppIcon: Identifiable, Equatable, Sendable {
    let id: String
    let name: String
}

/// Applies the chosen icon to the running app and remembers it. The bundle is never modified: a Finder
/// custom icon or a swapped `.icns` adds "resource fork, Finder information, or similar detritus" to a
/// signed bundle and `codesign --verify --strict` fails, so the choice is runtime-only (Dock, ⌘-Tab, window
/// and About) while Finder and Launchpad keep showing the default. `AIRSHIP_ICON=<id>` previews one.
enum AppIconManager {
    static let key = "appIcon"
    static let defaultID = "ink"
    static let all: [AppIcon] = [
        AppIcon(id: "ink", name: "Ink"),
        AppIcon(id: "paper", name: "Paper"),
        AppIcon(id: "graphite", name: "Graphite"),
        AppIcon(id: "indigo", name: "Indigo"),
        AppIcon(id: "dusk", name: "Dusk"),
        AppIcon(id: "blueprint", name: "Blueprint"),
    ]

    static func icon(_ id: String) -> AppIcon? { all.first { $0.id == id } }

    /// The effective choice: the environment override, else the stored id, else the default. Unknown ids
    /// (an older build, a removed variant) fall back to the default.
    static func stored(defaults: UserDefaults = .standard, env: [String: String] = ProcessInfo.processInfo.environment) -> String {
        if let raw = env["AIRSHIP_ICON"], icon(raw) != nil { return raw }
        if let raw = defaults.string(forKey: key), icon(raw) != nil { return raw }
        return defaultID
    }

    /// The icon's image from the bundled assets, cached; nil when the assets are not shipped (a bare
    /// `swift build` binary without the resource bundle).
    nonisolated(unsafe) private static var cache: [String: NSImage] = [:]
    static func image(for id: String) -> NSImage? {
        if let hit = cache[id] { return hit }
        guard let dir = AppIconAssets.directory() else { return nil }
        for ext in ["icns", "png"] {
            let url = dir.appendingPathComponent("\(id).\(ext)")
            if let image = NSImage(contentsOf: url) { cache[id] = image; return image }
        }
        return nil
    }

    /// Sets the running app's icon. The default id resets to the bundle's own icon so Dock and Finder agree.
    @MainActor static func apply(_ id: String) {
        if id == defaultID { NSApplication.shared.applicationIconImage = nil; return }
        if let image = image(for: id) { NSApplication.shared.applicationIconImage = image }
    }

    /// Persists and applies a choice; called by the picker.
    @MainActor static func select(_ id: String, defaults: UserDefaults = .standard) {
        guard icon(id) != nil else { return }
        defaults.set(id, forKey: key)
        apply(id)
    }

    /// Re-applies the stored (or overridden) icon; call once at launch before the first window appears.
    @MainActor static func applyStored() { apply(stored()) }
}
