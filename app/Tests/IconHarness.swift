import AppKit

@main struct IconHarness {
    static func check(_ condition: @autoclosure () -> Bool, _ message: String) {
        precondition(condition(), message)
    }

    static func main() throws {
        let suite = "airship.tests.icons.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        check(Set(AppIconManager.all.map(\.id)).count == 6, "six distinct icon choices")
        check(AppIconManager.stored(defaults: defaults, env: [:]) == "ink", "default icon")
        defaults.set("missing", forKey: AppIconManager.key)
        check(AppIconManager.stored(defaults: defaults, env: [:]) == "ink", "unknown icon falls back")
        defaults.set("graphite", forKey: AppIconManager.key)
        check(AppIconManager.stored(defaults: defaults, env: [:]) == "graphite", "stored icon survives relaunch")
        check(AppIconManager.stored(defaults: defaults, env: ["AIRSHIP_ICON": "paper"]) == "paper", "preview overrides storage")
        guard let directory = AppIconAssets.directory() else { fatalError("icon assets missing") }
        for icon in AppIconManager.all {
            for ext in ["png", "icns"] {
                let url = directory.appendingPathComponent("\(icon.id).\(ext)")
                check(FileManager.default.fileExists(atPath: url.path), "missing \(url.lastPathComponent)")
                check(NSImage(contentsOf: url)?.isValid == true, "invalid \(url.lastPathComponent)")
            }
            check(AppIconManager.image(for: icon.id)?.isValid == true, "cannot load \(icon.id)")
        }
        print("Icon regressions passed")
    }
}
