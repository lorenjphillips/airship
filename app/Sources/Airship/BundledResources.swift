import Foundation
import GhosttyTerminal

/// Distribution probe: exercise the actual dependency accessors without starting
/// AppKit, a terminal, or a runtime. The release test denies the build directory.
enum BundledResources {
    static func checkIfRequested() {
        guard ProcessInfo.processInfo.environment["AIRSHIP_CHECK_RESOURCES"] == "1" else { return }
        let resources = Bundle.main.resourceURL?.resolvingSymlinksInPath().path ?? ""
        let locations: [String: URL?] = [
            "icons": AppIconAssets.directory(),
            "terminal": GhosttyRuntimeResources.directoryURL,
            "terminfo": GhosttyRuntimeResources.terminfoDirectoryURL,
        ]
        var valid = !resources.isEmpty
        for (name, url) in locations.sorted(by: { $0.key < $1.key }) {
            let path = url?.resolvingSymlinksInPath().path ?? ""
            var directory: ObjCBool = false
            let exists = FileManager.default.fileExists(atPath: path, isDirectory: &directory)
            let bundled = exists && directory.boolValue && path.hasPrefix(resources + "/")
            print("\(name): \(bundled ? "ok" : "missing or outside bundle")")
            valid = valid && bundled
        }
        exit(valid ? 0 : 1)
    }
}
