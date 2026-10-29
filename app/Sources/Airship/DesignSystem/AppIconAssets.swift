import Foundation

/// Where bundled alternate-icon files live, if any ship: `Contents/Resources/AppIcons` in a staged app (`build.sh`),
/// the SwiftPM resource bundle, or `app/Resources/AppIcons` above a development binary.
enum AppIconAssets {
    static func directory(env: [String: String] = ProcessInfo.processInfo.environment) -> URL? {
        if let override = env["AIRSHIP_APP_ICONS"], !override.isEmpty { return URL(fileURLWithPath: override) }
        let fm = FileManager.default
        var candidates: [URL] = []
        if let staged = Bundle.main.resourceURL?.appendingPathComponent("AppIcons") { candidates.append(staged) }
        if let exe = Bundle.main.executableURL?.resolvingSymlinksInPath() {
            var dir = exe.deletingLastPathComponent()
            // A bare SwiftPM executable keeps its resources beside the binary.
            // Resolve optionally: Bundle.module traps when a bundle is missing.
            candidates.append(dir.appendingPathComponent("Airship_Airship.bundle/AppIcons"))
            for _ in 0..<7 {
                for sub in ["Resources/AppIcons", "app/Resources/AppIcons"] { candidates.append(dir.appendingPathComponent(sub)) }
                dir.deleteLastPathComponent()
            }
        }
        var isDir: ObjCBool = false
        return candidates.first { fm.fileExists(atPath: $0.resolvingSymlinksInPath().path, isDirectory: &isDir) && isDir.boolValue }
    }
}
