import XCTest
@testable import Airship

@MainActor final class SessionLaunchTests: XCTestCase {
    private func agent(_ runtime: String, _ account: String) -> LaunchAgent {
        LaunchAgent(runtime: runtime, account: runtime + ":" + account, installed: true, signed_in: true, default_model: "alpha-large", default_effort: "high",
                    models: [LaunchModel(id: "alpha-large", label: "Alpha Large", efforts: ["low", "high"]), LaunchModel(id: "alpha-small", label: "Alpha Small", efforts: ["low"])])
    }

    private func snapshot() -> LaunchSnapshot {
        var snapshot = LaunchSnapshot()
        snapshot.hosts = [
            LaunchHost(host: "studio", reachable: true, accepts: ["orchestrator", "agent"], agents: [agent("claude", "default"), agent("codex", "default"), agent("codex", "work")],
                       last: LaunchLast(cwd: "/workspace/project", runtime: "codex", account: "codex:work", model: "alpha-small", effort: "low")),
            LaunchHost(host: "box-a", reachable: true, accepts: ["agent", "lane"], agents: [agent("claude", "default")]),
            LaunchHost(host: "box-b", reachable: false),
        ]
        snapshot.projects = [ProjectEntry(host: "studio", path: "/workspace/project", name: "project", repository: true, last_used: 100, uses: 3),
                             ProjectEntry(host: "box-a", path: "/srv/airship", name: "airship", repository: true)]
        return snapshot
    }

    private func store(_ runner: SessionRunner) throws -> (AirshipStore, UserDefaults) {
        let suite = "session-launch-" + UUID().uuidString
        let preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { preferences.removePersistentDomain(forName: suite) }
        let store = AirshipStore(env: [:], runner: runner, preferences: preferences)
        store.inventory = [InventoryHost(id: "studio", local: true), InventoryHost(id: "box-a")]
        store.frames["studio"] = HostStatus(id: "studio", reachable: true, units: [])
        store.frames["box-a"] = HostStatus(id: "box-a", reachable: true, units: [])
        store.launchCatalog.replace(snapshot(), persist: false)
        return (store, preferences)
    }

    func testStartIsOneCommandWithPromptAccountAndRequestID() {
        let target = LaunchTarget(host: "studio", cwd: "~/src/example", runtime: "codex", account: "codex:work", model: "alpha-small", effort: "low")
        XCTAssertEqual(target.argv(role: "orchestrator", requestID: "id-1", prompt: "Fix it", multipleAccounts: true),
                       ["start", "example-d1", "--role", "orchestrator", "--host", "studio", "--runtime", "codex", "--account", "work", "--cwd", "~/src/example", "--model", "alpha-small", "--provider", "", "--effort", "low", "--request-id", "id-1", "--prompt", "Fix it"])
        XCTAssertEqual(LaunchTarget(host: "box-a").argv(role: "agent", requestID: nil, prompt: " ", multipleAccounts: false), ["start", "--role", "agent", "--host", "box-a", "--cwd", "~", "--idle"])
    }

    func testResolverRepairsLocallyAndNeverBlanks() {
        let base = snapshot()
        let first = LaunchResolver.initial(snapshot: base, local: "studio")
        XCTAssertEqual(first, LaunchTarget(host: "studio", cwd: "/workspace/project", runtime: "codex", account: "codex:work", model: "alpha-small", effort: "low"))
        var moved = first; moved.host = "box-a"; moved.cwd = "/srv/airship"
        let repaired = LaunchResolver.repair(moved, previous: first, snapshot: base, local: "studio")
        XCTAssertEqual(repaired.runtime, "claude")
        XCTAssertEqual(repaired.account, "claude:default")
        XCTAssertEqual(repaired.model, "alpha-small")
        XCTAssertEqual(repaired.cwd, "/srv/airship")
        XCTAssertEqual(LaunchResolver.issue(LaunchTarget(host: "box-b"), snapshot: base), .unreachable)
        XCTAssertEqual(LaunchResolver.role(accepts: ["agent", "lane"]), "agent")
        XCTAssertTrue(LaunchResolver.multipleAccounts(base, host: "studio", runtime: "codex"))
        XCTAssertFalse(LaunchResolver.multipleAccounts(base, host: "studio", runtime: "claude"))
    }

    func testFuzzyFinderRanksNamesAndMachines() {
        let index = ProjectIndex(projects: snapshot().projects, labels: ["studio": "Studio", "box-a": "Box A"], now: 200)
        XCTAssertEqual(index.search("air").first?.path, "/srv/airship")
        XCTAssertEqual(index.search("box-a air").count, 1)
        XCTAssertEqual(index.search("studio air").count, 0)
        XCTAssertEqual(index.recents().map(\.name), ["project"])
        XCTAssertNil(FuzzyMatch.score("xyz", in: "airship"))
        XCTAssertGreaterThan(FuzzyMatch.score("air", in: "airship") ?? 0, FuzzyMatch.score("air", in: "data-pipeline-router") ?? 0)
    }

    func testNewIsPrefilledWithoutCommandsAndRestoresItsText() async throws {
        let runner = SessionRunner()
        let (store, preferences) = try store(runner)
        let before = runner.calls.count
        store.beginNew()
        let draft = try XCTUnwrap(store.pendingSession)
        XCTAssertEqual(draft.target.runtime, "codex")
        XCTAssertEqual(draft.target.cwd, "/workspace/project")
        XCTAssertFalse(runner.calls.dropFirst(before).contains { ["start", "send", "stop", "config"].contains($0.first ?? "") })
        draft.text = "Plan the next change"
        store.beginNew()
        XCTAssertTrue(store.pendingSession === draft)
        store.editDraft(draft) { $0.host = "box-a" }
        XCTAssertEqual(draft.target.runtime, "claude")
        XCTAssertNotNil(preferences.data(forKey: AirshipStore.draftKey))
        store.closeTerminal(); store.beginNew()
        XCTAssertEqual(store.pendingSession?.text, "Plan the next change")
        XCTAssertEqual(store.pendingSession?.target.host, "box-a")
        XCTAssertTrue(ShellActions.enabled(.pickWhere, store))
        XCTAssertTrue(ShellActions.enabled(.chatSend, store))
    }

    func testLaunchSendsOneStartAndRetriesWithTheSameRequest() async throws {
        let runner = SessionRunner()
        let (store, preferences) = try store(runner)
        store.beginNew()
        let draft = try XCTUnwrap(store.pendingSession)
        draft.text = "Review the project"
        runner.failure = .local("timeout", "The CLI timed out")
        await store.launchDraft(draft)
        XCTAssertEqual(draft.failure?.code, "timeout")
        XCTAssertNil(draft.opened)
        XCTAssertEqual(draft.text, "Review the project")
        runner.failure = nil
        await store.launchDraft(draft)
        let starts = runner.calls.filter { $0.first == "start" }
        XCTAssertEqual(starts.count, 2)
        XCTAssertEqual(starts[0].firstIndex(of: "--request-id").map { starts[0][$0 + 1] }, draft.requestID)
        XCTAssertEqual(starts[1].firstIndex(of: "--request-id").map { starts[1][$0 + 1] }, draft.requestID)
        XCTAssertEqual(starts[1].firstIndex(of: "--prompt").map { starts[1][$0 + 1] }, "Review the project")
        XCTAssertFalse(runner.calls.contains { ["send", "wait", "operation"].contains($0.first ?? "") })
        XCTAssertEqual(store.terminal?.target, "fresh")
        XCTAssertNil(store.pendingSession)
        XCTAssertNil(preferences.data(forKey: AirshipStore.draftKey))
        XCTAssertEqual(store.launchCatalog.snapshot.last, draft.target)
    }

    func testOlderServiceWithoutRequestIDsStillStarts() async throws {
        let runner = SessionRunner()
        runner.rejectRequestID = true
        let (store, _) = try store(runner)
        store.beginNew()
        let draft = try XCTUnwrap(store.pendingSession)
        draft.text = "Older service"
        await store.launchDraft(draft)
        let starts = runner.calls.filter { $0.first == "start" }
        XCTAssertEqual(starts.count, 2)
        XCTAssertFalse(starts[1].contains("--request-id"))
        XCTAssertNotNil(draft.opened)
    }

    func testMockDraftsAreNeverDurable() throws {
        let suite = "session-launch-mock-" + UUID().uuidString
        let preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { preferences.removePersistentDomain(forName: suite) }
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"], preferences: preferences)
        store.beginNew()
        store.pendingSession?.text = "Synthetic"
        store.saveNewDraft(store.pendingSession)
        XCTAssertNil(preferences.data(forKey: AirshipStore.draftKey))
        XCTAssertNil(store.savedDraft())
    }

    func testFinderStateSkipsRowsThatCannotBeChosen() {
        let items = [FinderItem(id: "a", title: "Alpha"), FinderItem(id: "b", title: "Beta", disabledReason: "Unreachable"), FinderItem(id: "c", title: "Gamma")]
        var state = FinderState()
        state.settle(items)
        state.move(1, in: items)
        XCTAssertEqual(state.current(items)?.id, "c")
        state.move(1, in: items)
        XCTAssertEqual(state.current(items)?.id, "a")
        XCTAssertEqual(FinderState.filter(items, query: "gam").map(\.id), ["c"])
    }

    func testAccountRowsAndLimitAlternative() {
        var base = snapshot()
        base.accounts["studio"] = [
            RuntimeAccount(id: "codex:default", runtime: "codex", name: "default", default: true, signed_in: true, windows: [AccountWindow(id: "5h", used_percent: 100, resets_at: 600)], exhausted_until: 600),
            RuntimeAccount(id: "codex:work", runtime: "codex", name: "work", home: "/workspace/accounts/work", signed_in: true, windows: [AccountWindow(id: "5h", used_percent: 10, resets_at: 600)]),
        ]
        let rows = AgentRows.items(host: "studio", snapshot: base, selected: ("codex", "codex:work"), now: 100)
        XCTAssertEqual(rows.map(\.title), ["Claude Code", "Codex · default", "Codex · work"])
        XCTAssertEqual(LaunchResolver.alternative(to: "codex:default", runtime: "codex", host: "studio", snapshot: base, now: 100)?.id, "codex:work")
        XCTAssertEqual(UnitAccount.restartArgv(Unit(name: "planner"), account: "codex:work"), ["restart", "planner", "--account", "work"])
    }
}

private final class SessionRunner: CLIRunner, @unchecked Sendable {
    let path: String? = nil
    private let lock = NSLock()
    private var recorded: [[String]] = []
    private var stored: Envelope?
    private var rejects = false
    var calls: [[String]] { lock.withLock { recorded } }
    var failure: Envelope? {
        get { lock.withLock { stored } }
        set { lock.withLock { stored = newValue } }
    }
    var rejectRequestID: Bool {
        get { lock.withLock { rejects } }
        set { lock.withLock { rejects = newValue } }
    }

    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        lock.withLock { recorded.append(CLIArgs.full(args, host: host)) }
        guard args.first == "start" else { return .success() }
        if rejectRequestID, args.contains("--request-id") {
            var rejected = Envelope.local("usage", "unexpected argument --request-id")
            rejected.error?.kind = "usage"
            return rejected
        }
        if let failure { return failure }
        func value(_ flag: String) -> String { args.firstIndex(of: flag).map { args[$0 + 1] } ?? "" }
        return .success(.object(["unit": .object(["host": .string(value("--host")), "name": .string("fresh"), "runtime": .string(value("--runtime")), "dir": .string(value("--cwd")), "activity": .string("starting")])]))
    }

    func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { .success() }
}
