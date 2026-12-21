import Foundation
import Observation

@main struct ZoomHarness {
    static func main() {
        var checks = 0
        func check(_ condition: Bool, _ message: String) {
            checks += 1
            precondition(condition, message)
        }
        let suite = "airship-zoom-test-" + UUID().uuidString
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let state = ZoomState(defaults: defaults, env: [:])
        check(state.level == 0 && state.scale == 1 && state.terminalFontSize == 12, "first launch")
        state.step(1)
        check(state.level == 1 && state.percentage == "110%", "one key, one increment")
        check(abs(state.terminalFontSize - 13.2) < 0.001, "terminal uses same scale")
        check(ZoomState(defaults: defaults, env: [:]).level == 1, "persists across launches")
        state.set(100)
        check(state.level == 4 && state.percentage == "140%", "upper clamp")
        state.step(1)
        check(state.level == 4, "upper repeated key")
        state.set(-100)
        check(state.level == -2 && state.percentage == "80%", "lower clamp")
        state.step(-1)
        check(state.level == -2, "lower repeated key")
        state.set(0)
        check(ZoomState(defaults: defaults, env: [:]).level == 0, "actual size persists")
        defaults.set(999, forKey: ZoomState.key)
        check(ZoomState(defaults: defaults, env: [:]).level == 4, "invalid stored level clamps")
        let preview = ZoomState(defaults: defaults, env: ["AIRSHIP_PREVIEW": "1", "AIRSHIP_PREVIEW_ZOOM": "-2"])
        check(preview.level == -2, "preview override")
        preview.step(1)
        check(defaults.integer(forKey: ZoomState.key) == 999, "preview never writes preferences")
        check(ZoomState(defaults: defaults, env: ["AIRSHIP_PREVIEW": "1"]).level == 0, "preview ignores real preferences")
        check(ZoomState(defaults: defaults, env: ["AIRSHIP_PREVIEW": "1", "AIRSHIP_PREVIEW_ZOOM": "garbage"]).level == 0, "invalid preview defaults to actual size")
        let originalLevel = ZoomState.shared.level
        defer { ZoomState.shared.set(originalLevel) }
        for level in ZoomState.levels {
            ZoomState.shared.set(level)
            let scale = ZoomState.scale(for: level)
            check(Space.sidebarRowHeight == 28 * scale, "sidebar row height at level \(level)")
            check(Space.rowH1 == 32 * scale, "explorer and settings row height at level \(level)")
        }
        print("\(checks) zoom checks passed")
    }
}
