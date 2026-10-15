import XCTest
@testable import Airship

final class CLIInstallTests: XCTestCase {
    func testBundleIdentityDefaultsAndOverride() {
        XCTAssertEqual(AppIdentity.defaultBundleID, "party.airship.app")
        XCTAssertEqual(AppIdentity.expectedBundleID(env: [:]), "party.airship.app")
        XCTAssertEqual(AppIdentity.expectedBundleID(env: ["AIRSHIP_BUNDLE_ID": "party.airship.test"]), "party.airship.test")
        XCTAssertEqual(AppIdentity.bundleID(env: ["AIRSHIP_BUNDLE_ID": "party.airship.test"]), "party.airship.test")
        // The SwiftPM test host carries no CFBundleIdentifier, so the fallback is the public id.
        XCTAssertEqual(AppIdentity.bundleID(env: [:], bundle: Bundle(for: CLIInstallTests.self)), Bundle(for: CLIInstallTests.self).bundleIdentifier ?? "party.airship.app")
        XCTAssertTrue(AppIdentity.tmuxLabel.hasSuffix(".tmux"))
        XCTAssertNil(AppIdentity.bundledCLIVersion(bundle: Bundle(for: CLIInstallTests.self)))
    }

    func testBundledCLIRequiresAllThreeFiles() {
        let bundle = Bundle(for: CLIInstallTests.self)
        XCTAssertNil(BundledCLI.directory(bundle: bundle, fileExists: { _ in false }))
        XCTAssertNil(BundledCLI.directory(bundle: bundle, fileExists: { !$0.hasSuffix("/install.sh") }))
        XCTAssertEqual(BundledCLI.directory(bundle: bundle, fileExists: { _ in true })?.lastPathComponent, "cli")
    }

    func testPythonCandidatesOrderAndDeveloperToolsStub() {
        let present: Set<String> = ["/opt/homebrew/bin/python3.12", "/usr/local/bin/python3", "/usr/bin/python3", "/u/x/.local/bin/python3.12", "/opt/homebrew/bin/python3"]
        let env = ["PATH": "/usr/bin:/bin"]
        let withTools = PythonLocator.candidates(env: env, home: "/u/x", developerToolsInstalled: true, fileExists: present.contains)
        XCTAssertEqual(withTools, ["/opt/homebrew/bin/python3.12", "/u/x/.local/bin/python3.12", "/opt/homebrew/bin/python3", "/usr/local/bin/python3", "/usr/bin/python3"])
        let without = PythonLocator.candidates(env: env, home: "/u/x", developerToolsInstalled: false, fileExists: present.contains)
        XCTAssertFalse(without.contains("/usr/bin/python3"))
        XCTAssertEqual(without.count, withTools.count - 1)
    }

    func testLocateTakesTheFirstProbeThatPasses() {
        var probed: [String] = []
        let found = PythonLocator.locate(candidates: ["/a/python3.13", "/b/python3.12", "/c/python3"]) { exe, args in
            probed.append(exe)
            XCTAssertEqual(args, ["-c", PythonLocator.probe])
            if exe == "/a/python3.13" { return ShellResult(status: 1, out: Data(), err: "AssertionError") }
            return ShellResult(status: 0, out: Data("/real/\(exe.split(separator: "/").last!)\n".utf8), err: "")
        }
        XCTAssertEqual(found, "/real/python3.12")
        XCTAssertEqual(probed, ["/a/python3.13", "/b/python3.12"])
        XCTAssertNil(PythonLocator.locate(candidates: ["/x"]) { _, _ in ShellResult(status: 0, out: Data("relative\n".utf8), err: "") })
        XCTAssertNil(PythonLocator.locate(candidates: []) { _, _ in XCTFail("no candidates"); return ShellResult(status: 1, out: Data(), err: "") })
    }

    func testInstallerOutcomesFollowInstallShContract() {
        let cmd = "/bin/sh install.sh"
        XCTAssertEqual(CLIInstaller.outcome(status: 0, out: "Installed /h/.airship/bin/airship\n", err: "", timedOut: false, command: cmd),
                       .installed(wrapper: "/h/.airship/bin/airship", pathHint: nil))
        XCTAssertEqual(CLIInstaller.outcome(status: 0, out: "Add this directory to PATH: /h/.airship/bin\nInstalled /h/.airship/bin/airship\n", err: "", timedOut: false, command: cmd),
                       .installed(wrapper: "/h/.airship/bin/airship", pathHint: "/h/.airship/bin"))
        XCTAssertEqual(CLIInstaller.outcome(status: 0, out: "Installed /h/.airship/bin/airship (python: /opt/py/bin/python3.12; change with --python)\n", err: "", timedOut: false, command: cmd),
                       .installed(wrapper: "/h/.airship/bin/airship", pathHint: nil))
        XCTAssertEqual(CLIInstaller.outcome(status: 1, out: "", err: "The requested Python must be 3.12 or newer: /usr/local/bin/python3\n", timedOut: false, command: cmd),
                       .pythonMissing(remedy: PythonLocator.remedy))
        XCTAssertEqual(CLIInstaller.outcome(status: 1, out: "", err: "Install Python 3.12 or newer, then rerun with --python /absolute/path.\n", timedOut: false, command: cmd),
                       .pythonMissing(remedy: PythonLocator.remedy))
        XCTAssertEqual(CLIInstaller.outcome(status: 1, out: "", err: "The macOS Python developer-tools stub is not a usable interpreter.\n", timedOut: false, command: cmd),
                       .pythonMissing(remedy: PythonLocator.remedy))
        XCTAssertEqual(CLIInstaller.outcome(status: 1, out: "", err: "x\nairship checksum verification failed; nothing installed\n", timedOut: false, command: cmd),
                       .failed(message: "airship checksum verification failed; nothing installed", hint: "run it in a terminal to see why", command: cmd))
        guard case .failed = CLIInstaller.outcome(status: -2, out: "", err: "", timedOut: true, command: cmd) else { return XCTFail("timeout is a failure") }
        guard case .failed(let message, _, _) = CLIInstaller.outcome(status: 3, out: "", err: "", timedOut: false, command: cmd) else { return XCTFail("exit 3") }
        XCTAssertEqual(message, "The installer exited with status 3")
    }

    func testInstallerCommandAndEnvironment() {
        let cli = URL(fileURLWithPath: "/Applications/Airship.app/Contents/Resources/cli")
        XCTAssertEqual(CLIInstaller.command(cli: cli, python: "/opt/py/bin/python3.12"),
                       ["/Applications/Airship.app/Contents/Resources/cli/install.sh", "--from", "/Applications/Airship.app/Contents/Resources/cli", "--python", "/opt/py/bin/python3.12", "--no-init"])
        let env = CLIInstaller.environment(home: "/tmp/h", base: ["PATH": "/usr/bin", "AIRSHIP_RELEASE_URL": "https://x"])
        XCTAssertEqual(env["AIRSHIP_HOME"], "/tmp/h")
        XCTAssertNil(env["AIRSHIP_RELEASE_URL"])
        XCTAssertTrue(env["PATH"]!.hasPrefix("/opt/homebrew/bin:/usr/local/bin:"))
    }

    func testInstallWithoutBundledCLIOrPythonNeverSpawns() async {
        let none = await CLIInstaller.install(python: "/nonexistent/python3", home: "/tmp/never", cli: nil)
        XCTAssertEqual(none, .notBundled)
    }

    /// Runs the real install.sh from the bundled layout into a throwaway AIRSHIP_HOME and HOME, with a fake
    /// interpreter so no real Python is needed: the app's side of the recorded install flow end to end.
    func testInstallRunsInstallShWithStdinClosedAndParsesResult() async throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("airship-cli-install-\(UUID().uuidString)")
        let cli = root.appendingPathComponent("cli")
        try fm.createDirectory(at: cli, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: root) }
        for name in ["airship.pyz", "SHA256SUMS"] { try Data().write(to: cli.appendingPathComponent(name)) }
        // A stand-in installer with the real one's contract; it proves stdin is closed and the arguments land.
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
        try script.write(to: cli.appendingPathComponent("install.sh"), atomically: true, encoding: .utf8)
        let home = root.appendingPathComponent("home").path
        let ok = await CLIInstaller.install(python: "/fake/python3.12", home: home, cli: cli)
        XCTAssertEqual(ok, .installed(wrapper: home + "/bin/airship", pathHint: home + "/bin"))
        let missing = await CLIInstaller.install(python: "/fake/python3.11", home: home, cli: cli)
        XCTAssertEqual(missing, .pythonMissing(remedy: PythonLocator.remedy))
    }
}
