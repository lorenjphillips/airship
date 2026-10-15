import Foundation

/// Who this app is: the bundle id every other identifier derives from, and the versions the
/// build stamped into Info.plist. `AIRSHIP_BUNDLE_ID` overrides for isolated test bundles.
enum AppIdentity {
    static let defaultBundleID = "party.airship.app"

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
        return url.pathExtension == "app" && parts.contains("Applications")
            && !parts.contains("Volumes") && !parts.contains("AppTranslocation")
    }

    static func rehostArguments(app url: URL = Bundle.main.bundleURL) -> [String] {
        ["server", "rehost", "app", "--app", url.path]
    }

    /// `CFBundleShortVersionString`; nil when running from a bare SwiftPM binary.
    static func version(bundle: Bundle = .main) -> String? {
        bundle.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
    }

    /// `AirshipCLIVersion`: the version of the `airship.pyz` staged into the bundle.
    static func bundledCLIVersion(bundle: Bundle = .main) -> String? {
        bundle.object(forInfoDictionaryKey: "AirshipCLIVersion") as? String
    }
}

/// `Contents/Resources/cli/`: the matching `airship.pyz`, its `SHA256SUMS` and the installer.
enum BundledCLI {
    static let files = ["airship.pyz", "SHA256SUMS", "install.sh"]

    static func directory(bundle: Bundle = .main, fileExists: (String) -> Bool = { FileManager.default.fileExists(atPath: $0) }) -> URL? {
        guard let dir = bundle.resourceURL?.appendingPathComponent("cli") else { return nil }
        return files.allSatisfy({ fileExists(dir.appendingPathComponent($0).path) }) ? dir : nil
    }
}

/// A Python 3.12+ for the installer. The probe is install.sh's own, so the app never picks an
/// interpreter the installer would then reject.
enum PythonLocator {
    static let probe = "import os,sys; assert sys.version_info >= (3,12); print(os.path.realpath(sys.executable))"
    static let remedy = "Install Python 3.12 or newer (python.org, or `brew install python@3.12`), then check again or choose it."
    static let downloadURL = "https://www.python.org/downloads/macos/"
    static let homebrewCommand = "brew install python@3.12"

    /// Candidates in order: versioned names along PATH, the common package-manager locations, and
    /// Apple's `/usr/bin/python3` only when the developer tools are installed (otherwise it is a
    /// stub that opens an installation dialog).
    static func candidates(env: [String: String] = ProcessInfo.processInfo.environment,
                           home: String = NSHomeDirectory(),
                           developerToolsInstalled: Bool = xcodeSelectSucceeds(),
                           fileExists: (String) -> Bool = { FileManager.default.isExecutableFile(atPath: $0) }) -> [String] {
        let dirs = Shell.path(env["PATH"]).split(separator: ":").map(String.init)
        var out: [String] = []
        func add(_ p: String) { if !out.contains(p), fileExists(p) { out.append(p) } }
        for name in ["python3.14", "python3.13", "python3.12"] { for d in dirs { add(d + "/" + name) } }
        add(home + "/.local/bin/python3.12")
        for p in ["/opt/homebrew/bin/python3", "/usr/local/bin/python3", "/opt/homebrew/opt/python@3.12/bin/python3.12"] { add(p) }
        for base in [home + "/.local/share/uv/python", home + "/Library/Application Support/uv/python"] {
            for entry in ((try? FileManager.default.contentsOfDirectory(atPath: base)) ?? []).sorted(by: >) where entry.hasPrefix("cpython-3.1") {
                add(base + "/" + entry + "/bin/python3")
            }
        }
        for d in dirs where d != "/usr/bin" { add(d + "/python3") }
        if developerToolsInstalled { add("/usr/bin/python3") }
        return out
    }

    static func xcodeSelectSucceeds() -> Bool {
        Shell.runSync("/usr/bin/xcode-select", ["-p"], timeout: 10).ok
    }

    /// The first candidate that passes the probe, as the absolute path it reports.
    static func locate(candidates: [String], run: (String, [String]) -> ShellResult = { Shell.runSync($0, $1, timeout: 10) }) -> String? {
        for candidate in candidates {
            let r = run(candidate, ["-c", probe])
            guard r.ok, let line = String(decoding: r.out, as: UTF8.self).split(separator: "\n").first else { continue }
            let path = String(line)
            if path.hasPrefix("/") { return path }
        }
        return nil
    }

    static func locate() async -> String? {
        let found = candidates()
        return await withCheckedContinuation { cont in
            DispatchQueue.global(qos: .utility).async { cont.resume(returning: locate(candidates: found)) }
        }
    }
}

enum CLIInstallOutcome: Equatable, Sendable {
    /// `wrapper` is `$AIRSHIP_HOME/bin/airship`; `pathHint` is the directory install.sh asked to add to PATH.
    case installed(wrapper: String, pathHint: String?)
    /// No interpreter qualified: show `PythonLocator.remedy` and a "Choose Python…" picker.
    case pythonMissing(remedy: String)
    /// This copy of the app carries no CLI (a bare SwiftPM binary): ask for a complete app download.
    case notBundled
    case failed(message: String, hint: String, command: String)

    var message: String {
        switch self {
        case .installed(let wrapper, let hint): return hint.map { "Installed \(wrapper). Add this directory to PATH: \($0)" } ?? "Installed \(wrapper)"
        case .pythonMissing(let remedy): return remedy
        case .notBundled: return "This build carries no CLI; download a complete Airship app."
        case .failed(let message, _, _): return message
        }
    }
}

/// Installs the bundled CLI through the CLI's own recorded install flow: `install.sh --from
/// <bundle>/cli --no-init`, which writes `$AIRSHIP_HOME/{lib,bin}` and journals the `~/.local/bin`
/// symlink. Never prompts (stdin is closed) and never runs `init`; onboarding step 4 does that.
enum CLIInstaller {
    static let timeout: TimeInterval = 120

    static func command(cli: URL, python: String) -> [String] {
        [cli.appendingPathComponent("install.sh").path, "--from", cli.path, "--python", python, "--no-init"]
    }

    static func environment(home: String, base: [String: String] = ProcessInfo.processInfo.environment) -> [String: String] {
        var env = base
        env["AIRSHIP_HOME"] = home
        env["PATH"] = Shell.path(base["PATH"])
        env.removeValue(forKey: "AIRSHIP_RELEASE_URL")
        return env
    }

    /// Reads install.sh's stdout/stderr contract: `Installed <wrapper> (python: …; change with --python)`,
    /// `Add this directory to PATH: <dir>` (stdout), and exit 1 with a Python remedy on stderr.
    static func outcome(status: Int32, out: String, err: String, timedOut: Bool, command: String) -> CLIInstallOutcome {
        if timedOut { return .failed(message: "The installer timed out", hint: "run it in a terminal to see why", command: command) }
        let lines = out.split(separator: "\n").map(String.init)
        if status == 0, let installed = lines.last(where: { $0.hasPrefix("Installed ") }) {
            let hint = lines.last(where: { $0.hasPrefix("Add this directory to PATH: ") })
                .map { String($0.dropFirst("Add this directory to PATH: ".count)) }
            var wrapper = String(installed.dropFirst("Installed ".count))
            if let note = wrapper.range(of: " (python: ") { wrapper = String(wrapper[..<note.lowerBound]) }
            return .installed(wrapper: wrapper, pathHint: hint)
        }
        let problem = err.split(separator: "\n").last.map(String.init) ?? ""
        if problem.contains("3.12 or newer") || problem.contains("Python executable not found") || problem.contains("developer-tools stub") {
            return .pythonMissing(remedy: PythonLocator.remedy)
        }
        return .failed(message: problem.isEmpty ? "The installer exited with status \(status)" : problem, hint: "run it in a terminal to see why", command: command)
    }

    /// `python` nil means locate one; pass the user's choice from a file picker to skip the probe.
    static func install(python: String? = nil, home: String = AirshipPaths.home(), cli: URL? = BundledCLI.directory()) async -> CLIInstallOutcome {
        guard let cli else { return .notBundled }
        var located = python
        if located == nil { located = await PythonLocator.locate() }
        guard let interpreter = located else { return .pythonMissing(remedy: PythonLocator.remedy) }
        let argv = command(cli: cli, python: interpreter)
        let shown = "AIRSHIP_HOME=\(Shell.q(home)) /bin/sh " + Shell.join(argv)
        let r = await Shell.run("/bin/sh", argv, env: environment(home: home), timeout: timeout)
        return outcome(status: r.status, out: String(decoding: r.out, as: UTF8.self), err: r.err, timedOut: r.timedOut, command: shown)
    }
}
