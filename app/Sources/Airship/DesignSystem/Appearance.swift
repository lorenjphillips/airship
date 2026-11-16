import SwiftUI
import AppKit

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

    static func stored(defaults: UserDefaults = .standard, env: [String: String] = ProcessInfo.processInfo.environment) -> Appearance {
        if let raw = env["AIRSHIP_APPEARANCE"], let a = Appearance(rawValue: raw) { return a }
        return defaults.string(forKey: key).flatMap(Appearance.init(rawValue:)) ?? .dark
    }

    @MainActor static var current: Appearance {
        get { stored() }
        set {
            if ProcessInfo.processInfo.environment["AIRSHIP_PREVIEW"] != "1" { UserDefaults.standard.set(newValue.rawValue, forKey: key) }
            ThemeState.shared.followAppearance(newValue)
        }
    }

    @MainActor func apply() {
        ThemeState.shared.apply()
    }

    @MainActor static func applyStored() { stored().apply() }
}
