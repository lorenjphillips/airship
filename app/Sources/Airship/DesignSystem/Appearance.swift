import SwiftUI
import AppKit

/// The in-app Appearance setting (§6.10, §10): System / Light / Dark, stored in `UserDefaults("appearance")`
/// and applied to `NSApp.appearance` so every window, sheet, popover and the terminal theme follow it.
/// `AIRSHIP_APPEARANCE=light|dark|system` overrides the stored value for previews.
enum Appearance: String, CaseIterable, Identifiable {
    case system, light, dark

    static let key = "appearance"
    var id: String { rawValue }
    var label: String {
        switch self {
        case .system: return "System"
        case .light: return "Light"
        case .dark: return "Dark"
        }
    }
    var nsAppearance: NSAppearance? {
        switch self {
        case .system: return nil
        case .light: return NSAppearance(named: .aqua)
        case .dark: return NSAppearance(named: .darkAqua)
        }
    }

    /// The effective choice: the environment override, else the stored setting, else System.
    static func stored(defaults: UserDefaults = .standard, env: [String: String] = ProcessInfo.processInfo.environment) -> Appearance {
        if let raw = env["AIRSHIP_APPEARANCE"], let a = Appearance(rawValue: raw) { return a }
        return defaults.string(forKey: key).flatMap(Appearance.init(rawValue:)) ?? .system
    }

    @MainActor static var current: Appearance {
        get { stored() }
        set {
            if ProcessInfo.processInfo.environment["AIRSHIP_PREVIEW"] != "1" { UserDefaults.standard.set(newValue.rawValue, forKey: key) }
            ThemeState.shared.followAppearance(newValue)
        }
    }

    /// Sets the app-wide appearance. Safe to call before the first window exists.
    @MainActor func apply() {
        ThemeState.shared.apply()
    }

    /// Applies the stored (or overridden) appearance; called once at launch before the first window.
    @MainActor static func applyStored() { stored().apply() }
}
