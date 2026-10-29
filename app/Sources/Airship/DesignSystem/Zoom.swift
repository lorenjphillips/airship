import Foundation
import Observation

/// One app-wide zoom, shared by type, spacing, native editors and the live terminal.
/// Native window geometry stays in points; content reflows inside it.
@Observable final class ZoomState {
    static let shared = ZoomState()
    static let key = "appZoomLevel"
    static let levels = -2...4
    private(set) var level: Int
    @ObservationIgnored private let defaults: UserDefaults
    @ObservationIgnored private let preview: Bool

    init(defaults: UserDefaults = .standard, env: [String: String] = ProcessInfo.processInfo.environment) {
        self.defaults = defaults
        preview = env["AIRSHIP_PREVIEW"] == "1"
        let requested = preview ? Int(env["AIRSHIP_PREVIEW_ZOOM"] ?? "0") ?? 0 : defaults.integer(forKey: Self.key)
        level = Self.clamp(requested)
    }
    static func clamp(_ level: Int) -> Int { min(levels.upperBound, max(levels.lowerBound, level)) }
    static func scale(for level: Int) -> CGFloat { CGFloat(10 + clamp(level)) / 10 }
    var scale: CGFloat { Self.scale(for: level) }
    var percentage: String { "\(Int((scale * 100).rounded()))%" }
    var terminalFontSize: Double { Double(12 * scale) }
    func set(_ requested: Int) {
        let next = Self.clamp(requested)
        guard level != next else { return }
        level = next
        if !preview { defaults.set(next, forKey: Self.key) }
    }
    func step(_ delta: Int) { set(level + delta) }
}
