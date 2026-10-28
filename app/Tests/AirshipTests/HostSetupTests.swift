import XCTest
@testable import Airship

@MainActor final class HostSetupTests: XCTestCase {
    func testMockSetupAndApprovalNeverMutateOrStartSessions() async throws {
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        let cli = try XCTUnwrap(store.cli as? MockCLI)
        let failure = await store.startMachineSetup(runtime: "codex", brief: "Synthetic setup brief")
        XCTAssertNil(failure)
        XCTAssertNil(store.pendingSession)
        XCTAssertNil(store.terminal)
        let approval = await store.approveMachine(HostSetupPreview.decision)
        XCTAssertTrue(approval.succeeded)
        XCTAssertTrue(cli.calls.isEmpty)
        XCTAssertEqual(store.sheet?.id, AppSheet.hostHealth("box-b").id)
    }

    func testBriefUsesCLIAndPreservesOptionLikeHints() async throws {
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        let cli = try XCTUnwrap(store.cli as? MockCLI)
        _ = await store.machineBrief(runtime: "codex", hint: "--json")
        XCTAssertEqual(cli.calls.last, ["host", "setup-prompt", "--runtime", "codex", "--json", "--", "--json"])
        XCTAssertFalse(cli.calls.contains { ["start", "ssh"].contains($0.first ?? "") })
    }

    func testProposalRoundTripRetainsEveryHealthCheck() throws {
        let original = HostSetupPreview.decision
        let decoded = try JSONDecoder().decode(Decision.self, from: JSONEncoder().encode(original))
        XCTAssertEqual(decoded, original)
        XCTAssertEqual(decoded.action?.check?.checks?.count, 5)
        XCTAssertEqual(decoded.action?.ssh, "box-b")
        XCTAssertEqual(decoded.recommendation, "Add machine")
        XCTAssertEqual(decoded.options, ["Not now"])
    }

    func testSetupLaunchPromptIsSubmittedAndLocal() {
        let state = CreateState(kind: "orchestrator", host: "studio", runtime: "codex", cwd: "~", prompt: "Help connect a machine")
        XCTAssertEqual(state.argv(), ["start", "--role", "orchestrator", "--host", "studio", "--runtime", "codex", "--cwd", "~", "--prompt", "Help connect a machine"])
        XCTAssertFalse(state.argv().contains("--permissions"))
        XCTAssertFalse(state.argv().contains("--idle"))
    }

    func testMachineApprovalIsExcludedFromBulkAcceptance() {
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        var frame = HostStatus(); frame.id = "studio"; frame.decisions = [HostSetupPreview.decision]
        store.frames["studio"] = frame
        XCTAssertTrue(ShellActions.recommendations(store).isEmpty)
    }

    func testAllSetupStatesAndApprovalLocationsHavePreviews() {
        let screens = Set(PreviewWindow.screens.map(\.name))
        for name in ["add-host", "add-host-codex", "add-host-manual", "add-host-copied", "add-host-working", "add-host-error", "add-host-health", "host-approval", "chat-host-approval"] {
            XCTAssertTrue(screens.contains(name), name)
        }
        XCTAssertEqual(CLIArgs.timeout(for: ["host", "approve"]), 600)
        XCTAssertEqual(CLIArgs.timeout(for: ["host", "propose"]), 120)
    }
}

private final class MachineSetupRunner: CLIRunner, @unchecked Sendable {
    let path: String? = "/mock/airship"
    var calls: [[String]] = []
    var result: Envelope
    init(_ result: Envelope) { self.result = result }
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        calls.append(CLIArgs.full(args, host: host))
        return result
    }
    func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { .local("unexpected_call", "No detached jobs allowed") }
}

@MainActor extension HostSetupTests {
    func testSetupOpensReturnedLocalUnitInChatAndFreezesReplacement() async throws {
        let runner = MachineSetupRunner(.success(.object(["unit": .object(["host": .string("studio"), "name": .string("setup-unit"), "runtime": .string("codex"), "dir": .string("~")])])))
        let suite = "machine-setup-" + UUID().uuidString
        let preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { preferences.removePersistentDomain(forName: suite) }
        let store = AirshipStore(env: [:], runner: runner, preferences: preferences)
        store.inventory = [InventoryHost(id: "studio", local: true)]
        let failure = await store.startMachineSetup(runtime: "codex", brief: "Connect box-b")
        XCTAssertNil(failure)
        XCTAssertEqual(runner.calls.first, ["start", "--role", "orchestrator", "--host", "studio", "--runtime", "codex", "--cwd", "~", "--prompt", "Connect box-b", "--json"])
        let target = try XCTUnwrap(store.terminal)
        XCTAssertEqual(target.target, "setup-unit")
        XCTAssertEqual(store.terminalModes[target.id], false)
        XCTAssertTrue(store.sessions[target.id]?.submitted == true)
    }
}
