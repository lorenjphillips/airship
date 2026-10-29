import XCTest
@testable import Airship

@MainActor final class SessionLaunchTests: XCTestCase {
    func testNewArgumentsLeaveNamingAndModelsToCLIAndNeverSendKickoff() {
        let state = CreateState(kind: "orchestrator", host: "box-a", runtime: "codex", cwd: "~/src/example")
        XCTAssertEqual(state.argv(), ["start", "--role", "orchestrator", "--host", "box-a", "--runtime", "codex", "--idle", "--cwd", "~/src/example"])
        XCTAssertFalse(state.argv().contains("--prompt"))
        XCTAssertFalse(state.argv().contains("--model"))
    }

    func testEveryKindHasAPlainIdleDraftLaunch() {
        for kind in ["orchestrator", "agent", "lane"] {
            let state = CreateState(kind: kind, host: "build-box", runtime: "codex", cwd: "/workspace/project")
            XCTAssertEqual(state.argv(plainSession: true), ["start", "--role", kind, "--host", "build-box", "--runtime", "codex", "--idle", "--cwd", "/workspace/project"])
        }
    }

    func testSubmissionPermanentlyLocksPlacementAndCollapsesBar() {
        let session = SessionLaunch(CreateState(kind: "orchestrator"))
        XCTAssertTrue(session.editable)
        session.busy = true; XCTAssertFalse(session.editable)
        session.busy = false; session.markSubmitted()
        XCTAssertFalse(session.editable); XCTAssertFalse(session.expanded)
        session.expanded = true; session.markSubmitted()
        XCTAssertTrue(session.expanded, "Later feed frames must not close details the user reopened")
        XCTAssertFalse(session.editable, "Expanding the bar must never make a live unit replaceable")
    }

    func testMockNeverStartsStopsOrReplacesAUnit() async throws {
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        let cli = try XCTUnwrap(store.cli as? MockCLI)
        let original = CreateState(kind: "orchestrator", host: "box-a", runtime: "claude")
        let session = SessionLaunch(original)
        session.target = TermTarget(host: "box-a", target: "fresh", title: "fresh")
        await store.startSession(session, resolve: true)
        var changed = original; changed.host = "box-b"
        await store.replaceSession(session, with: changed)
        XCTAssertTrue(cli.calls.isEmpty)
        XCTAssertEqual(session.state.host, original.host)
        XCTAssertFalse(session.busy)
    }

    func testDraftNewRetargetsWithoutStartingAndPreservesText() async throws {
        let runner = SessionRunner([])
        let (store, _) = try fixtureStore(runner)
        store.beginNew("orchestrator")
        let draft = try XCTUnwrap(store.pendingSession)
        draft.text = "Plan the next change"
        store.beginNew("agent")
        XCTAssertTrue(store.pendingSession === draft)
        XCTAssertEqual(draft.text, "Plan the next change")
        XCTAssertEqual(draft.state.kind, "agent")
        await draft.resolution?.value
        XCTAssertFalse(runner.calls.contains { ["start", "stop", "send", "wait"].contains($0.first ?? "") })
        XCTAssertTrue(ShellActions.enabled(.sessionNext, store))
        XCTAssertTrue(ShellActions.enabled(.chatSend, store))
        XCTAssertTrue(ShellActions.enabled(.chatMode, store))
        draft.busy = true
        XCTAssertFalse(ShellActions.enabled(.sessionNext, store))
        XCTAssertFalse(ShellActions.enabled(.chatSend, store))
        XCTAssertFalse(ShellActions.enabled(.chatMode, store))
    }

    func testModelChoicesRoundTripWithoutTurningInheritedValuesIntoOverrides() throws {
        let inherited = ModelSelection()
        let restored = try JSONDecoder().decode(ModelSelection.self, from: JSONEncoder().encode(inherited))
        XCTAssertTrue(restored.flags.isEmpty)
        let override = ModelSelection(model: "example-model", effort: "high", context: "70%")
        XCTAssertEqual(try JSONDecoder().decode(ModelSelection.self, from: JSONEncoder().encode(override)), override)
    }

    func testLaneReferencesUseFullFrameworkPattern() {
        let role = Role(name: "review", kind: "lane", ref: RoleRef(type: "text", pattern: "[0-9]+"))
        XCTAssertTrue(role.accepts(ref: "42"))
        XCTAssertFalse(role.accepts(ref: "issue42"))
        XCTAssertFalse(role.accepts(ref: "42suffix"))
    }

    func testCreationSheetsAreRetiredAndRequiredScreensRemain() {
        let screens = Set(PreviewWindow.screens.map(\.name))
        for old in ["new-orchestrator", "new-agent", "new-lane", "settings-models", "settings-framework"] { XCTAssertFalse(screens.contains(old)) }
        for new in ["session-fresh", "session-popover", "session-running", "session-failure", "session-lane", "settings-defaults"] { XCTAssertTrue(screens.contains(new)) }
        XCTAssertEqual(SettingsView.panes, ["General", "Appearance", "Defaults", "Hosts", "Providers", "About"])
    }
}

private final class SessionRunner: CLIRunner, @unchecked Sendable {
    let path: String? = "/mock/airship"
    private let lock = NSLock()
    var replies: [Envelope]
    var calls: [[String]] = []
    init(_ replies: [Envelope]) { self.replies = replies }
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        lock.withLock {
            calls.append(CLIArgs.full(args, host: host))
            if args.prefix(2) == ["models", "defaults"], let index = replies.firstIndex(where: { $0.data?["role_runtimes"] != nil }) { return replies.remove(at: index) }
            if args.prefix(2) == ["models", "ls"], let index = replies.firstIndex(where: { $0.data?["hosts"] != nil }) { return replies.remove(at: index) }
            return replies.isEmpty ? .local("unexpected_call", "No scripted result") : replies.removeFirst()
        }
    }
    func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { .local("unexpected_call", "Detached jobs are forbidden in this test") }
}

@MainActor extension SessionLaunchTests {
    private func fixtureStore(_ runner: SessionRunner) throws -> (AirshipStore, UserDefaults) {
        let suite = "session-tests-" + UUID().uuidString
        let preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { preferences.removePersistentDomain(forName: suite) }
        return (AirshipStore(env: [:], runner: runner, preferences: preferences), preferences)
    }
    private func created(_ runtime: String = "claude", name: String = "fresh") -> Envelope {
        .success(.object(["unit": .object(["host": .string("box-a"), "name": .string(name), "runtime": .string(runtime), "dir": .string("/project"), "activity": .string("idle")])]))
    }

    func testNewUsesAvailableRuntimeAndHostProjectWithoutPersistingAnImplicitOverride() async throws {
        let runner = SessionRunner([
            .success(.object(["config": .object(["hosts": .object(["box-a": .object(["repos": .object(["project": .string("/project")])])])])])),
            .success(.object(["hosts": .array([.object(["id": .string("box-a"), "runtimes": .object(["codex": .object(["installed": .bool(true), "logged_in": .bool(true)])])])])])),
            .success(.object(["role_runtimes": .object(["orchestrator": .string("claude")])])),
            created("codex")
        ])
        let (store, preferences) = try fixtureStore(runner)
        let session = SessionLaunch(CreateState(kind: "orchestrator", host: "box-a"))
        store.pendingSession = session
        await store.resolveDraft(session)
        XCTAssertFalse(runner.calls.contains { $0.first == "start" })
        XCTAssertTrue(session.editable)
        await store.startSession(session)
        XCTAssertEqual(session.state.runtime, "codex")
        XCTAssertEqual(session.state.cwd, "/project")
        XCTAssertEqual(store.terminal?.target, "fresh")
        XCTAssertNil(store.pendingSession)
        XCTAssertTrue(runner.calls.last?.contains("--idle") == true)
        XCTAssertNil(preferences.string(forKey: "newRuntime.box-a"), "An implicit default must not shadow future settings changes")
        XCTAssertEqual(RecentFolders.list(host: "box-a", defaults: preferences), ["/project"])
    }

    func testStopFailureNeverStartsReplacementAndRetainsOriginalAddress() async throws {
        let runner = SessionRunner([created(), created(), .local("unreachable", "Host unavailable", hint: "Retry when reachable")])
        let (store, _) = try fixtureStore(runner)
        let session = SessionLaunch(CreateState(kind: "orchestrator", host: "box-a", runtime: "claude"))
        store.pendingSession = session
        await store.startSession(session)
        var changed = session.state; changed.runtime = "codex"
        await store.replaceSession(session, with: changed)
        XCTAssertEqual(runner.calls.map { $0.first! }, ["start", "show", "stop"])
        XCTAssertEqual(session.target?.target, "fresh")
        XCTAssertNotNil(session.failure)
        XCTAssertTrue(store.pendingSession === session)
        XCTAssertNil(store.terminal)
    }

    func testLiveObservationPreventsStopEvenBeforeFeedCatchesUp() async throws {
        let runner = SessionRunner([created(), .success(.object(["unit": .object(["activity": .string("working")])]))])
        let (store, _) = try fixtureStore(runner)
        let session = SessionLaunch(CreateState(kind: "orchestrator", host: "box-a", runtime: "claude"))
        store.pendingSession = session
        await store.startSession(session)
        var changed = session.state; changed.runtime = "codex"
        await store.replaceSession(session, with: changed)
        XCTAssertEqual(runner.calls.map { $0.first! }, ["start", "show"])
        XCTAssertTrue(session.submitted)
        XCTAssertEqual(store.terminal?.target, "fresh")
        XCTAssertEqual(session.state.runtime, "claude")
    }

    func testReplacementIsStopThenStartAndReturnsFocusToReturnedAddress() async throws {
        let runner = SessionRunner([created(), created(), .success(), created("codex", name: "replacement")])
        let (store, _) = try fixtureStore(runner)
        let session = SessionLaunch(CreateState(kind: "orchestrator", host: "box-a", runtime: "claude"))
        store.pendingSession = session
        await store.startSession(session)
        var changed = session.state; changed.runtime = "codex"
        await store.replaceSession(session, with: changed)
        XCTAssertEqual(runner.calls.map { $0.first! }, ["start", "show", "stop", "start"])
        XCTAssertEqual(store.terminal?.target, "replacement")
        XCTAssertEqual(session.state.runtime, "codex")
        XCTAssertFalse(session.submitted)
        XCTAssertTrue(ShellState.shared.terminalAutofocus)
    }
}
