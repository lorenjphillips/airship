import XCTest
@testable import Airship

@MainActor final class RuntimeSignInTests: XCTestCase {
    func testUnknownAndMissingFieldsDecodeWithoutSigningIn() throws {
        let missing = try JSONDecoder().decode(RuntimeSignInState.self, from: Data("{}".utf8))
        XCTAssertFalse(missing.active)
        XCTAssertNil(missing.browserURL)
        let unknown = try JSONDecoder().decode(RuntimeSignInState.self, from: Data("{\"state\":\"future\",\"extra\":true}".utf8))
        XCTAssertEqual(unknown.label, "Sign-in needs checking")
    }

    func testUnitLoginBlockWinsUntilANewAttemptCompletes() async {
        let runner = SignInRunner()
        let model = RuntimeSignInModel(host: "box-a", runtime: "claude")
        runner.result = .success(.object(["state": .string("signed_in"), "logged_in": .bool(true)]))
        await model.read(runner)
        XCTAssertEqual(model.statusLabel(blocked: true, since: 100), "Sign-in required")
        XCTAssertFalse(model.recoveredLogin(since: 100))
        runner.result = .success(.object(["state": .string("waiting"), "attempt": .string("new-attempt")]))
        await model.start(runner, mock: false)
        runner.result = .success(.object(["state": .string("signed_in"), "attempt": .string("new-attempt")]))
        await model.read(runner)
        XCTAssertTrue(model.recoveredLogin(since: 100))
        XCTAssertEqual(model.statusLabel(blocked: true, since: 100), "Ready to restart")
        let completion = model.completedAt
        await model.read(runner)
        XCTAssertEqual(model.completedAt, completion, "Recheck must not turn an old attempt into a new completion")
        XCTAssertFalse(model.recoveredLogin(since: Date().timeIntervalSince1970 + 10))
    }

    func testRecoveryTitlesNeverUseTerminalText() {
        for kind in ["login", "trust", "bypass_confirm", "picker", "future"] {
            let blocked = Blocked(kind: kind, text: "unrelated screen tail")
            XCTAssertFalse(blocked.recoveryTitle(runtime: "Claude Code", host: "Box A").contains("unrelated"))
            XCTAssertNotNil(blocked.recoveryHint)
        }
        XCTAssertEqual(Blocked(kind: "login").recoveryTitle(runtime: "Claude Code", host: "Box A"), "Claude Code isn't signed in on Box A")
    }

    func testBrowserOpensOnlyReviewedActiveEndpoints() {
        for url in ["https://auth.openai.com/codex/device", "https://claude.ai/oauth/authorize?state=synthetic",
                    "https://claude.com/cai/oauth/authorize?state=synthetic"] {
            XCTAssertNotNil(RuntimeSignInState(state: "waiting", url: url).browserURL)
            XCTAssertNil(RuntimeSignInState(state: "expired", url: url).browserURL)
        }
        for url in ["http://auth.openai.com/codex/device", "https://auth.openai.com.attacker.invalid/codex/device",
                    "file:///tmp/example", "https://user@claude.ai/oauth/authorize", "https://claude.ai:8443/oauth/authorize",
                    "https://claude.ai/oauth/authorize#unexpected"] {
            XCTAssertNil(RuntimeSignInState(state: "waiting", url: url).browserURL)
        }
    }

    func testEachHostAndRuntimeOwnsItsState() {
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        let first = store.runtimeSignIn(host: "box-a", runtime: "codex")
        XCTAssertTrue(first === store.runtimeSignIn(host: "box-a", runtime: "codex"))
        XCTAssertFalse(first === store.runtimeSignIn(host: "box-b", runtime: "codex"))
        XCTAssertFalse(first === store.runtimeSignIn(host: "box-a", runtime: "claude"))
    }

    func testStartReadCodeAndCancelAddressTheSameHostAndAttempt() async {
        let runner = SignInRunner()
        let model = RuntimeSignInModel(host: "box-a", runtime: "claude")
        runner.result = .success(.object(["state": .string("waiting"), "attempt": .string("current-attempt")]))
        await model.start(runner, mock: false)
        await model.read(runner)
        await model.update(runner, mock: false, code: "browser-code#current-state")
        await model.update(runner, mock: false)
        XCTAssertEqual(runner.calls, [
            ["runtimes", "sign-in", "claude", "--host", "box-a", "--json"],
            ["runtimes", "sign-in-status", "claude", "--host", "box-a", "--json"],
            ["runtimes", "sign-in", "claude", "--attempt", "current-attempt", "--code", "browser-code#current-state", "--host", "box-a", "--json"],
            ["runtimes", "sign-in", "claude", "--attempt", "current-attempt", "--cancel", "--host", "box-a", "--json"]
        ])
    }

    func testFailureRecoveryNeverRetainsTheReturnCode() async {
        let runner = SignInRunner()
        let model = RuntimeSignInModel(host: "box-b", runtime: "claude")
        model.snapshot = RuntimeSignInState(state: "waiting", attempt: "attempt")
        runner.result = .local("sign_in_changed", "This attempt ended", hint: "Check sign-in status")
        await model.update(runner, mock: false, code: "browser-code#current-state")
        XCTAssertEqual(model.failure?.error?.message, "This attempt ended")
        XCTAssertEqual(model.failedCommand, ["runtimes", "sign-in-status", "claude"])
        XCTAssertFalse(Shell.join(model.failedCommand).contains("browser-code"))
    }

    func testMockActionsNeverRunNativeLoginOrOpenBrowser() async {
        let runner = SignInRunner()
        let model = RuntimeSignInModel(host: "box-a", runtime: "codex")
        await model.start(runner, mock: true)
        XCTAssertFalse(model.openOnArrival)
        XCTAssertTrue(model.snapshot?.active == true)
        await model.update(runner, mock: true)
        XCTAssertEqual(model.snapshot?.state, "cancelled")
        XCTAssertTrue(runner.calls.isEmpty)
    }

    func testLocalSetupLetsTheCLIResolveItsHost() async {
        let runner = SignInRunner()
        let model = RuntimeSignInModel(host: "", runtime: "codex")
        await model.read(runner)
        XCTAssertFalse(runner.calls[0].contains("--host"))
    }

    func testSyntheticStatesAndPreviewsCoverBothRuntimes() throws {
        let root = try XCTUnwrap(Fixtures.directory())
        let screens = Set(PreviewWindow.screens.map(\.name))
        for phase in ["signed_out", "waiting", "signed_in", "failed", "expired", "cancelled"] {
            XCTAssertTrue(screens.contains("sign-in-" + phase))
            for runtime in ["claude", "codex"] {
                let data = try Data(contentsOf: root.appendingPathComponent("sign-in-" + runtime + "-" + phase + ".json"))
                let envelope = try JSONDecoder().decode(Envelope.self, from: data)
                let state = try XCTUnwrap(envelope.data(as: RuntimeSignInState.self))
                XCTAssertEqual(state.runtime, runtime)
                XCTAssertEqual(state.state, phase)
                XCTAssertEqual(state.active, phase == "waiting")
            }
        }
        XCTAssertNotNil(Shortcuts.find(.runtimeSignIn).noKeyReason)
    }
}

private final class SignInRunner: CLIRunner, @unchecked Sendable {
    let path: String? = "/mock/airship"
    var calls: [[String]] = []
    var result: Envelope = .success(.object(["state": .string("signed_out")]))
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        calls.append(CLIArgs.full(args, host: host))
        return result
    }
    func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { .local("unexpected_call", "Unexpected process") }
}
