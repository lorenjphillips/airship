import Foundation

// Runs the bundled-CLI installer logic without an XCTest installation (app/Tests/check.sh dist compiles it with
// swiftc against Model, CLI, Feed and CLIInstall). The XCTest twin is AirshipTests/CLIInstallTests.swift.
@main struct CLIInstallHarness {
    static func check(_ condition: Bool, _ what: String) { if !condition { fatalError("CLIInstall regression: " + what) } }

    static func main() async throws {
        check(AppIdentity.defaultBundleID == "party.airship.app", "default bundle id")
        check(AppIdentity.expectedBundleID(env: [:]) == "party.airship.app", "expected bundle id")
        check(AppIdentity.expectedBundleID(env: ["AIRSHIP_BUNDLE_ID": "party.airship.test"]) == "party.airship.test", "bundle id override")
        check(AppIdentity.bundleID(env: ["AIRSHIP_BUNDLE_ID": "party.airship.test"]) == "party.airship.test", "bundle id env")
        check(AppIdentity.bundleID(env: [:]) == "party.airship.app", "bare binary falls back to the public id")
        check(AppIdentity.tmuxLabel == "party.airship.app.tmux", "tmux label")
        check(AppIdentity.version() == nil && AppIdentity.bundledCLIVersion() == nil, "bare binary has no versions")

        for path in ["/Applications/Airship.app", "/u/test/Applications/Airship.app"] {
            check(AppIdentity.canHostServer(at: URL(fileURLWithPath: path)), "installed app can host")
            check(AppIdentity.rehostArguments(app: URL(fileURLWithPath: path)) == ["server", "rehost", "app", "--app", path], "explicit running bundle")
        }
        for path in ["/Volumes/Airship/Airship.app", "/private/tmp/AppTranslocation/Applications/Airship.app", "/u/test/Downloads/Airship.app", "/tmp/Airship"] {
            check(!AppIdentity.canHostServer(at: URL(fileURLWithPath: path)), "temporary app must move first")
        }

        check(BundledCLI.directory(fileExists: { _ in false }) == nil, "no cli dir")
        check(BundledCLI.directory(fileExists: { !$0.hasSuffix("/install.sh") }) == nil, "cli dir needs install.sh")
        check(BundledCLI.directory(fileExists: { _ in true })?.lastPathComponent == "cli", "cli dir")

        let cmd = "/bin/sh install.sh"
        check(CLIInstaller.outcome(status: 0, out: "Installed /h/.airship/bin/airship\n", err: "", timedOut: false, command: cmd) == .installed(wrapper: "/h/.airship/bin/airship", pathHint: nil), "installed")
        check(CLIInstaller.outcome(status: 0, out: "Add this directory to PATH: /h/.airship/bin\nInstalled /h/.airship/bin/airship\n", err: "", timedOut: false, command: cmd) == .installed(wrapper: "/h/.airship/bin/airship", pathHint: "/h/.airship/bin"), "path hint")
        check(CLIInstaller.outcome(status: 1, out: "", err: "x\nairship checksum verification failed; nothing installed\n", timedOut: false, command: cmd) == .failed(message: "airship checksum verification failed; nothing installed", hint: "run it in a terminal to see why", command: cmd), "checksum failure")
        guard case .failed = CLIInstaller.outcome(status: -2, out: "", err: "", timedOut: true, command: cmd) else { fatalError("timeout is a failure") }
        guard case .failed(let message, _, _) = CLIInstaller.outcome(status: 3, out: "", err: "", timedOut: false, command: cmd), message == "The installer exited with status 3" else { fatalError("exit status message") }

        let env = CLIInstaller.environment(home: "/tmp/h", base: ["PATH": "/usr/bin", "AIRSHIP_RELEASE_URL": "https://x"])
        check(env["AIRSHIP_HOME"] == "/tmp/h" && env["AIRSHIP_RELEASE_URL"] == nil && env["PATH"]!.hasPrefix("/opt/homebrew/bin:/usr/local/bin:"), "install environment")

        check(CLIInstaller.command(cli: URL(fileURLWithPath: "/bundle/cli")) == ["/bundle/cli/install.sh", "--from", "/bundle/cli", "--no-init"], "native install command")
        check(await CLIInstaller.install(home: "/fixture/never", cli: nil) == .notBundled, "not bundled")
        if let staged = ProcessInfo.processInfo.environment["AIRSHIP_STAGED_APP"], let bundle = Bundle(path: staged), let directory = BundledCLI.directory(bundle: bundle) {
            let root = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"] ?? NSTemporaryDirectory(), isDirectory: true).appendingPathComponent("airship-staged-install-\(UUID().uuidString)")
            try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
            defer { try? FileManager.default.removeItem(at: root) }
            let result = await CLIInstaller.install(home: root.path, cli: directory)
            guard case .installed(let executable, _) = result else { fatalError(result.message) }
            check(executable == root.appendingPathComponent("bin/airship").path, "native install destination")
            check(try Data(contentsOf: URL(fileURLWithPath: executable)) == Data(contentsOf: directory.appendingPathComponent("airship")), "native installed bytes")
        }
        print("CLIInstall regressions passed")
    }
}
