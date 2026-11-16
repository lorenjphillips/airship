import AppKit
import SwiftUI

struct AppIcon: Identifiable, Equatable, Sendable {
    let id: String
    let name: String
}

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

    static func stored(defaults: UserDefaults = .standard, env: [String: String] = ProcessInfo.processInfo.environment) -> String {
        if let raw = env["AIRSHIP_ICON"], icon(raw) != nil { return raw }
        if let raw = defaults.string(forKey: key), icon(raw) != nil { return raw }
        return defaultID
    }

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

    @MainActor static func apply(_ id: String) {
        if id == defaultID { NSApplication.shared.applicationIconImage = nil; return }
        if let image = image(for: id) { NSApplication.shared.applicationIconImage = image }
    }

    @MainActor static func select(_ id: String, defaults: UserDefaults = .standard) {
        guard icon(id) != nil else { return }
        defaults.set(id, forKey: key)
        apply(id)
    }

    @MainActor static func applyStored() { apply(stored()) }
}
