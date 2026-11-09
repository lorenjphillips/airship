import Foundation

/// Who this app is: the bundle id every other identifier derives from, and the versions the
/// build stamped into Info.plist. `AIRSHIP_BUNDLE_ID` overrides for isolated test bundles.
enum AppIdentity {
    static let defaultBundleID = "party.airship.app"
    static var isDevelopment: Bool { Bundle.main.bundleIdentifier == "party.airship.app.dev" }

    static func bundleID(env: [String: String] = ProcessInfo.processInfo.environment, bundle: Bundle = .main) -> String {
        if let id = env["AIRSHIP_BUNDLE_ID"], !id.isEmpty { return id }
        return bundle.bundleIdentifier ?? defaultBundleID
    }

    static var bundleID: String { bundleID() }

    /// The id a distributed bundle must carry (`AIRSHIP_BUNDLE_ID` for test copies): the
    /// "Open at login" gate compares the running bundle against this, never against itself.
    static func expectedBundleID(env: [String: String] = ProcessInfo.processInfo.environment) -> String {
        if let id = env["AIRSHIP_BUNDLE_ID"], !id.isEmpty { return id }
        return defaultBundleID
    }

    static var expectedBundleID: String { expectedBundleID() }

    /// The LaunchAgent label `server rehost app` writes and `TmuxHost` answers to.
    static var tmuxLabel: String { bundleID + ".tmux" }

    static func canHostServer(at url: URL = Bundle.main.bundleURL) -> Bool {
        let parts = url.standardizedFileURL.pathComponents
        return !isDevelopment && url.pathExtension == "app" && parts.contains("Applications")
            && !parts.contains("Volumes") && !parts.contains("AppTranslocation")
    }

    static func rehostArguments(app url: URL = Bundle.main.bundleURL) -> [String] {
        ["server", "rehost", "app", "--app", url.path]
    }

    /// `CFBundleShortVersionString`; nil when running from a bare SwiftPM binary.
    static func version(bundle: Bundle = .main) -> String? {
        bundle.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
    }

    static func bundledCLIVersion(bundle: Bundle = .main) -> String? {
        bundle.object(forInfoDictionaryKey: "AirshipCLIVersion") as? String
    }
}

enum BundledCLI {
    static let files = ["airship", "SHA256SUMS", "install.sh"]

    static func directory(bundle: Bundle = .main, fileExists: (String) -> Bool = { FileManager.default.fileExists(atPath: $0) }) -> URL? {
        guard let dir = bundle.resourceURL?.appendingPathComponent("cli") else { return nil }
        return files.allSatisfy({ fileExists(dir.appendingPathComponent($0).path) }) ? dir : nil
    }

    static func executable(bundle: Bundle = .main) -> URL? {
        guard let url = bundle.resourceURL?.appendingPathComponent("cli/airship"),
              FileManager.default.isExecutableFile(atPath: url.path) else { return nil }
        return url
    }
}

enum CLIInstallOutcome: Equatable, Sendable {
    case installed(wrapper: String, pathHint: String?)
    case notBundled
    case failed(message: String, hint: String, command: String)

    var message: String {
        switch self {
        case .installed(let executable, let hint): return hint.map { "Installed \(executable). Add this directory to PATH: \($0)" } ?? "Installed \(executable)"
        case .notBundled: return "This build carries no CLI; download a complete Airship app."
        case .failed(let message, _, _): return message
        }
    }
}

enum CLIInstaller {
    static let timeout: TimeInterval = 120

    static func command(cli: URL) -> [String] {
        [cli.appendingPathComponent("install.sh").path, "--from", cli.path, "--no-init"]
    }

    static func environment(home: String, base: [String: String] = ProcessInfo.processInfo.environment) -> [String: String] {
        var env = CLIArgs.environment(base)
        env["AIRSHIP_HOME"] = home
        env.removeValue(forKey: "AIRSHIP_RELEASE_URL")
        return env
    }

    static func outcome(status: Int32, out: String, err: String, timedOut: Bool, command: String) -> CLIInstallOutcome {
        if timedOut { return .failed(message: "The installer timed out", hint: "run it in a terminal to see why", command: command) }
        let lines = out.split(separator: "\n").map(String.init)
        if status == 0, let installed = lines.last(where: { $0.hasPrefix("Installed ") }) {
            let hint = lines.last(where: { $0.hasPrefix("Add this directory to PATH: ") })
                .map { String($0.dropFirst("Add this directory to PATH: ".count)) }
            return .installed(wrapper: String(installed.dropFirst("Installed ".count)), pathHint: hint)
        }
        let problem = err.split(separator: "\n").last.map(String.init) ?? ""
        return .failed(message: problem.isEmpty ? "The installer exited with status \(status)" : problem, hint: "run it in a terminal to see why", command: command)
    }

    static func install(home: String = AirshipPaths.home(), cli: URL? = BundledCLI.directory()) async -> CLIInstallOutcome {
        guard let cli else { return .notBundled }
        let argv = command(cli: cli)
        let shown = "AIRSHIP_HOME=\(Shell.q(home)) /bin/sh " + Shell.join(argv)
        let r = await Shell.run("/bin/sh", argv, env: environment(home: home), timeout: timeout)
        return outcome(status: r.status, out: String(decoding: r.out, as: UTF8.self), err: r.err, timedOut: r.timedOut, command: shown)
    }
}
