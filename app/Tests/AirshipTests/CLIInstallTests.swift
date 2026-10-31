import XCTest
@testable import Airship

final class CLIInstallTests: XCTestCase {
    func testIdentityAndBundledNativeFiles() {
        XCTAssertEqual(AppIdentity.defaultBundleID, "party.airship.app")
        XCTAssertEqual(AppIdentity.expectedBundleID(env: ["AIRSHIP_BUNDLE_ID": "party.airship.test"]), "party.airship.test")
        XCTAssertTrue(AppIdentity.tmuxLabel.hasSuffix(".tmux"))
        XCTAssertNil(AppIdentity.bundledCLIVersion(bundle: Bundle(for: Self.self)))
        XCTAssertEqual(BundledCLI.files, ["airship", "SHA256SUMS", "install.sh"])
        XCTAssertNil(BundledCLI.directory(fileExists: { _ in false }))
        XCTAssertNil(BundledCLI.directory(fileExists: { !$0.hasSuffix("/install.sh") }))
        for path in ["/Applications/Airship.app", "/u/test/Applications/Airship.app"] {
            XCTAssertTrue(AppIdentity.canHostServer(at: URL(fileURLWithPath: path)))
            XCTAssertEqual(AppIdentity.rehostArguments(app: URL(fileURLWithPath: path)), ["server", "rehost", "app", "--app", path])
        }
        for path in ["/Volumes/Airship.app", "/tmp/AppTranslocation/Applications/Airship.app", "/tmp/Airship"] {
            XCTAssertFalse(AppIdentity.canHostServer(at: URL(fileURLWithPath: path)))
        }
    }

    func testNativeLocationOrderAndAbsolutePATH() {
        let env = ["AIRSHIP_CLI": "/explicit/airship", "AIRSHIP_HOME": "/isolated", "PATH": "/bin:relative:/native/bin:/bin"]
        let candidates = CLILocator.candidates(env: env, override: "/settings/airship", bundled: "/bundle/airship")
        XCTAssertEqual(Array(candidates.prefix(4)), ["/explicit/airship", "/settings/airship", "/bundle/airship", "/isolated/bin/airship"])
        XCTAssertTrue(candidates.contains("/native/bin/airship"))
        XCTAssertFalse(candidates.contains("relative/airship"))
        XCTAssertEqual(candidates.filter { $0 == "/bin/airship" }.count, 1)
    }

    func testInstallerContract() {
        let directory = URL(fileURLWithPath: "/bundle/cli")
        XCTAssertEqual(CLIInstaller.command(cli: directory), ["/bundle/cli/install.sh", "--from", "/bundle/cli", "--no-init"])
        let env = CLIInstaller.environment(home: "/fixture/home", base: ["AIRSHIP_TEST_NO_SERVICES": "1", "AIRSHIP_RELEASE_URL": "https://example.invalid"])
        XCTAssertEqual(env["AIRSHIP_HOME"], "/fixture/home")
        XCTAssertEqual(env["AIRSHIP_TEST_NO_SERVICES"], "1")
        XCTAssertEqual(env["AIRSHIP_CLIENT"], "app")
        XCTAssertNil(env["AIRSHIP_RELEASE_URL"])
        XCTAssertEqual(CLIInstaller.outcome(status: 0, out: "Add this directory to PATH: /fixture/bin\nInstalled /fixture/bin/airship\n", err: "", timedOut: false, command: "install.sh"), .installed(wrapper: "/fixture/bin/airship", pathHint: "/fixture/bin"))
        guard case .failed = CLIInstaller.outcome(status: 1, out: "", err: "checksum failed", timedOut: false, command: "install.sh") else { return XCTFail("checksum failure") }
        guard case .failed = CLIInstaller.outcome(status: -2, out: "", err: "", timedOut: true, command: "install.sh") else { return XCTFail("timeout") }
    }

    func testMissingBundleDoesNotSpawn() async {
        let result = await CLIInstaller.install(home: "/fixture/never", cli: nil)
        XCTAssertEqual(result, .notBundled)
    }

    func testInstallerClosesInputAndPreservesIsolation() async throws {
        let root = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"] ?? NSTemporaryDirectory(), isDirectory: true).appendingPathComponent("airship-install-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let script = """
        set -eu
        [ "$1" = --from ] && [ "$2" = "$EXPECTED_CLI" ] && [ "$3" = --no-init ]
        [ "$AIRSHIP_TEST_NO_SERVICES" = 1 ] && [ "$AIRSHIP_CLIENT" = app ]
        if read -r line; then exit 2; fi
        echo "Installed $AIRSHIP_HOME/bin/airship"
        """
        try script.write(to: root.appendingPathComponent("install.sh"), atomically: true, encoding: .utf8)
        var env = CLIInstaller.environment(home: root.appendingPathComponent("home").path, base: ["HOME": root.path, "AIRSHIP_TEST_NO_SERVICES": "1"])
        env["EXPECTED_CLI"] = root.path
        let result = await Shell.run("/bin/sh", CLIInstaller.command(cli: root), env: env, timeout: 5)
        XCTAssertTrue(result.ok)
        XCTAssertEqual(CLIInstaller.outcome(status: result.status, out: String(decoding: result.out, as: UTF8.self), err: result.err, timedOut: result.timedOut, command: "install.sh"), .installed(wrapper: root.appendingPathComponent("home/bin/airship").path, pathHint: nil))
    }
    func testStagedNativeInstallerUsesOnlyDisposableHome() async throws {
        guard ProcessInfo.processInfo.environment["AIRSHIP_TEST_CONTAINED"] == "1",
              ProcessInfo.processInfo.environment["AIRSHIP_TEST_NO_SERVICES"] == "1",
              let staged = ProcessInfo.processInfo.environment["AIRSHIP_STAGED_APP"],
              let bundle = Bundle(path: staged), let cli = BundledCLI.directory(bundle: bundle) else {
            throw XCTSkip("PENDING: contained staged native bundle required")
        }
        let root = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"] ?? NSTemporaryDirectory(), isDirectory: true).appendingPathComponent("airship-native-install-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let result = await CLIInstaller.install(home: root.path, cli: cli)
        guard case .installed(let executable, _) = result else { return XCTFail(result.message) }
        XCTAssertEqual(executable, root.appendingPathComponent("bin/airship").path)
        XCTAssertTrue(FileManager.default.isExecutableFile(atPath: executable))
        XCTAssertEqual(try Data(contentsOf: URL(fileURLWithPath: executable)), try Data(contentsOf: cli.appendingPathComponent("airship")))
    }

}
