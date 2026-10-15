import Foundation

// Runs the bundled-CLI installer logic without an XCTest installation (app/Tests/test_dist.py compiles it with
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

        let present: Set<String> = ["/opt/homebrew/bin/python3.12", "/usr/local/bin/python3", "/usr/bin/python3", "/u/x/.local/bin/python3.12", "/opt/homebrew/bin/python3"]
        let withTools = PythonLocator.candidates(env: ["PATH": "/usr/bin:/bin"], home: "/u/x", developerToolsInstalled: true, fileExists: present.contains)
        check(withTools == ["/opt/homebrew/bin/python3.12", "/u/x/.local/bin/python3.12", "/opt/homebrew/bin/python3", "/usr/local/bin/python3", "/usr/bin/python3"], "candidate order: \(withTools)")
        let without = PythonLocator.candidates(env: ["PATH": "/usr/bin:/bin"], home: "/u/x", developerToolsInstalled: false, fileExists: present.contains)
        check(!without.contains("/usr/bin/python3") && without.count == withTools.count - 1, "developer-tools stub skipped")

        var probed: [String] = []
        let found = PythonLocator.locate(candidates: ["/a/python3.13", "/b/python3.12", "/c/python3"]) { exe, args in
            probed.append(exe)
            check(args == ["-c", PythonLocator.probe], "probe script")
            if exe == "/a/python3.13" { return ShellResult(status: 1, out: Data(), err: "AssertionError") }
            return ShellResult(status: 0, out: Data("/real/\(exe.split(separator: "/").last!)\n".utf8), err: "")
        }
        check(found == "/real/python3.12" && probed == ["/a/python3.13", "/b/python3.12"], "first passing probe wins")
        check(PythonLocator.locate(candidates: ["/x"]) { _, _ in ShellResult(status: 0, out: Data("relative\n".utf8), err: "") } == nil, "relative path rejected")

        let cmd = "/bin/sh install.sh"
        check(CLIInstaller.outcome(status: 0, out: "Installed /h/.airship/bin/airship\n", err: "", timedOut: false, command: cmd) == .installed(wrapper: "/h/.airship/bin/airship", pathHint: nil), "installed")
        check(CLIInstaller.outcome(status: 0, out: "Add this directory to PATH: /h/.airship/bin\nInstalled /h/.airship/bin/airship\n", err: "", timedOut: false, command: cmd) == .installed(wrapper: "/h/.airship/bin/airship", pathHint: "/h/.airship/bin"), "path hint")
        check(CLIInstaller.outcome(status: 0, out: "Installed /h/.airship/bin/airship (python: /opt/py/bin/python3.12; change with --python)\n", err: "", timedOut: false, command: cmd) == .installed(wrapper: "/h/.airship/bin/airship", pathHint: nil), "python note stripped")
        check(CLIInstaller.outcome(status: 1, out: "", err: "The requested Python must be 3.12 or newer: /usr/local/bin/python3\n", timedOut: false, command: cmd) == .pythonMissing(remedy: PythonLocator.remedy), "requested python too old")
        check(CLIInstaller.outcome(status: 1, out: "", err: "Install Python 3.12 or newer, then rerun with --python /absolute/path.\n", timedOut: false, command: cmd) == .pythonMissing(remedy: PythonLocator.remedy), "python missing")
        check(CLIInstaller.outcome(status: 1, out: "", err: "The macOS Python developer-tools stub is not a usable interpreter.\n", timedOut: false, command: cmd) == .pythonMissing(remedy: PythonLocator.remedy), "stub rejected")
        check(CLIInstaller.outcome(status: 1, out: "", err: "x\nairship checksum verification failed; nothing installed\n", timedOut: false, command: cmd) == .failed(message: "airship checksum verification failed; nothing installed", hint: "run it in a terminal to see why", command: cmd), "checksum failure")
        guard case .failed = CLIInstaller.outcome(status: -2, out: "", err: "", timedOut: true, command: cmd) else { fatalError("timeout is a failure") }
        guard case .failed(let message, _, _) = CLIInstaller.outcome(status: 3, out: "", err: "", timedOut: false, command: cmd), message == "The installer exited with status 3" else { fatalError("exit status message") }

        let cli = URL(fileURLWithPath: "/Applications/Airship.app/Contents/Resources/cli")
        check(CLIInstaller.command(cli: cli, python: "/opt/py/bin/python3.12") == ["/Applications/Airship.app/Contents/Resources/cli/install.sh", "--from", "/Applications/Airship.app/Contents/Resources/cli", "--python", "/opt/py/bin/python3.12", "--no-init"], "install command")
        let env = CLIInstaller.environment(home: "/tmp/h", base: ["PATH": "/usr/bin", "AIRSHIP_RELEASE_URL": "https://x"])
        check(env["AIRSHIP_HOME"] == "/tmp/h" && env["AIRSHIP_RELEASE_URL"] == nil && env["PATH"]!.hasPrefix("/opt/homebrew/bin:/usr/local/bin:"), "install environment")
        check(await CLIInstaller.install(python: "/nonexistent/python3", home: "/tmp/never", cli: nil) == .notBundled, "not bundled")

        // The real install.sh contract against a stand-in installer: stdin closed, arguments and AIRSHIP_HOME land.
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("airship-cli-install-\(UUID().uuidString)")
        let fake = root.appendingPathComponent("cli")
        try fm.createDirectory(at: fake, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: root) }
        for name in ["airship.pyz", "SHA256SUMS"] { try Data().write(to: fake.appendingPathComponent(name)) }
        let script = """
        #!/bin/sh
        set -eu
        [ "$1" = --from ] && [ "$3" = --python ] && [ "$5" = --no-init ] || { echo "bad args: $*" >&2; exit 2; }
        read -r line </dev/stdin && { echo "stdin was open" >&2; exit 2; } || true
        [ -n "${AIRSHIP_HOME:-}" ] || { echo 'no AIRSHIP_HOME' >&2; exit 2; }
        [ "$4" = /fake/python3.12 ] || { echo 'Install Python 3.12 or newer, then rerun with --python /absolute/path.' >&2; exit 1; }
        echo "Add this directory to PATH: $AIRSHIP_HOME/bin"
        echo "Installed $AIRSHIP_HOME/bin/airship"
        """
        try script.write(to: fake.appendingPathComponent("install.sh"), atomically: true, encoding: .utf8)
        let home = root.appendingPathComponent("home").path
        let ok = await CLIInstaller.install(python: "/fake/python3.12", home: home, cli: fake)
        check(ok == .installed(wrapper: home + "/bin/airship", pathHint: home + "/bin"), "end to end: \(ok)")
        let missing = await CLIInstaller.install(python: "/fake/python3.11", home: home, cli: fake)
        check(missing == .pythonMissing(remedy: PythonLocator.remedy), "end to end python missing: \(missing)")

        // The real installer from the staged bundle when one is given, into throwaway homes: the recorded flow itself.
        if let staged = ProcessInfo.processInfo.environment["AIRSHIP_STAGED_APP"], let python = ProcessInfo.processInfo.environment["AIRSHIP_TEST_PYTHON"] {
            let bundle = Bundle(path: staged)!
            let dir = BundledCLI.directory(bundle: bundle)
            check(dir != nil, "staged bundle carries cli/")
            check(AppIdentity.bundledCLIVersion(bundle: bundle) == AppIdentity.version(bundle: bundle), "AirshipCLIVersion matches the app version")
            let userHome = root.appendingPathComponent("user").path
            try fm.createDirectory(atPath: userHome, withIntermediateDirectories: true)
            setenv("HOME", userHome, 1)
            let real = await CLIInstaller.install(python: python, home: userHome + "/.airship", cli: dir)
            check(real == .installed(wrapper: userHome + "/.airship/bin/airship", pathHint: userHome + "/.airship/bin"), "real install: \(real)")
            check(fm.isExecutableFile(atPath: userHome + "/.airship/bin/airship") && fm.fileExists(atPath: userHome + "/.airship/lib/airship.pyz"), "wrapper and zipapp written")
            check(!fm.fileExists(atPath: userHome + "/.local/bin/airship"), "no symlink without ~/.local/bin on PATH")
            print("real installer: \(real.message)")
        }
        print("CLIInstall regressions passed")
    }
}
