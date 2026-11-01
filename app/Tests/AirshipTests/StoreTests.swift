import XCTest
@testable import Airship

private final class ScriptCLI: CLIRunner, @unchecked Sendable {
    let path: String? = "/mock/airship"
    var replies: [Envelope]
    var calls: [[String]] = []
    private let lock = NSLock()
    init(_ replies: [Envelope] = []) { self.replies = replies }
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        lock.withLock { calls.append(CLIArgs.full(args, host: host)); return replies.isEmpty ? .success() : replies.removeFirst() }
    }
    func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { lock.withLock { calls.append(CLIArgs.full(args, host: host)) }; return .success() }
}

final class StoreTests: XCTestCase {
    @MainActor func testInventoryOrderAndStaleErrorRecovery() async {
        let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        s.inventory = [InventoryHost(id: "box-a", local: false), InventoryHost(id: "studio", local: true), InventoryHost(id: "box-b", local: false)]
        XCTAssertEqual(s.hosts, ["studio", "box-a", "box-b"])
        s.feedUp = true
        s.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [Unit(name: "worker")]), ts: 1))
        XCTAssertFalse(s.isStale("box-a"))
        s.apply(.hostError(id: "box-a", error: BriefError(code: "transport", message: "offline"), ts: 2))
        XCTAssertTrue(s.isStale("box-a")); XCTAssertEqual(s.frames["box-a"]?.units?.first?.name, "worker")
        s.apply(.beat(id: "box-a", ts: 3)); XCTAssertTrue(s.isStale("box-a")); XCTAssertNotNil(s.frames["box-a"]?.error)
        s.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [Unit(name: "worker")]), ts: 4))
        XCTAssertFalse(s.isStale("box-a")); XCTAssertNil(s.frames["box-a"]?.error)
        s.shutdown()
    }
    @MainActor func testDecisionMovingRequeuesAndRetriesOnNewHostVerbatim() async {
        let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        let runner = ScriptCLI([.local("decision_moving", "moving"), .success()]); s.cli = runner
        let decision = Decision(id: "d-queue", host: "box-a", status: "open")
        let text = "  do exactly this\nTrailing space  "
        await s.answer(decision, host: "box-a", text: text)
        XCTAssertEqual(s.answers.items.count, 1)
        s.inventory = [InventoryHost(id: "box-b")]
        s.frames["box-b"] = HostStatus(id: "box-b", decisions: [Decision(id: "d-queue", status: "open")])
        await s.retryAnswers()
        XCTAssertTrue(s.answers.items.isEmpty)
        XCTAssertEqual(runner.calls.count, 2)
        XCTAssertTrue(runner.calls[1].contains("box-b")); XCTAssertTrue(runner.calls[1].contains(text)); XCTAssertTrue(runner.calls[1].contains("--operator"))
        s.shutdown()
    }
    @MainActor func testMovingAnswerDoesNotCallCLIUntilOpenAndFailureNeverDropsIt() async {
        let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        let runner = ScriptCLI([.local("unreachable", "offline")]); s.cli = runner
        await s.answer(Decision(id: "d-queue", status: "moving"), host: "box-a", text: "verbatim")
        XCTAssertTrue(runner.calls.isEmpty); XCTAssertEqual(s.answers.items.count, 1)
        s.inventory = [InventoryHost(id: "box-a")]; s.frames["box-a"] = HostStatus(id: "box-a", decisions: [Decision(id: "d-queue", status: "open")])
        await s.retryAnswers(); XCTAssertEqual(s.answers.items.count, 1); XCTAssertEqual(s.toast?.message, "offline")
        s.shutdown()
    }
    @MainActor func testSendNotReadyOffersQueueAction() async {
        let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        let runner = ScriptCLI([.local("not_ready", "working"), .success(.object(["result": .string("queued"), "message_id": .string("message")]))]); s.cli = runner
        s.frames["box-a"] = HostStatus(id: "box-a", units: [Unit(name: "worker", activity: "idle")])
        s.openTerminal("box-a", "worker")
        let target = s.terminal!
        s.chat.draft = "  hello\n"
        s.chat.send(target, store: s)
        for _ in 0..<1000 where s.chat.isSending(target) { await Task.yield() }
        XCTAssertFalse(s.chat.isSending(target))
        XCTAssertEqual(s.toast?.retryLabel, "Send when ready"); XCTAssertNotNil(s.toast?.retry)
        let inputID = s.chat.inputs.last?.id
        XCTAssertEqual(s.chat.draft, "  hello\n")
        s.toast?.retry?()
        for _ in 0..<1000 where s.chat.isSending(target) { await Task.yield() }
        XCTAssertEqual(runner.calls.count, 2)
        XCTAssertTrue(runner.calls.last?.contains("--queue") == true)
        XCTAssertTrue(runner.calls.last?.contains("  hello\n") == true)
        XCTAssertEqual(s.chat.inputs.last?.id, inputID)
        XCTAssertEqual(s.chat.inputs.last?.phase, .queued)
        s.shutdown()
    }
    @MainActor func testMessageSheetRetryPreservesEqualIndependentComposerDraft() async {
        let runner = ScriptCLI([.local("not_ready", "working"), .success(.object(["result": .string("queued"), "message_id": .string("message")]))])
        let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"], runner: runner)
        defer { s.shutdown() }
        let unit = Unit(name: "worker", activity: "idle")
        s.frames["box-a"] = HostStatus(id: "box-a", units: [unit])
        s.openTerminal("box-a", "worker")
        s.chat.draft = "  Equal text\n"
        let message = UnitMessageDraft(host: "box-a", unit: unit)
        message.load(store: s); message.text = s.chat.draft
        await message.send(store: s)
        XCTAssertNil(s.toast?.retry)
        XCTAssertEqual(message.text, "  Equal text\n")
        XCTAssertEqual(s.chat.draft, message.text)
        XCTAssertEqual(message.receipt?.restoresDraft, false)
        XCTAssertEqual(message.receipt?.phase, .notAttempted)
        await message.send(store: s)
        XCTAssertEqual(s.chat.draft, "  Equal text\n")
        XCTAssertTrue(message.text.isEmpty)
        XCTAssertEqual(message.receipt?.phase, .queued)
        XCTAssertEqual(runner.calls.filter { $0.contains("--queue") }.count, 2)
    }
    func testEvacuateOfferThresholds() {
        XCTAssertTrue(EvacuateOfferPolicy.battery(PowerState(onBattery: true, percent: 15)))
        XCTAssertFalse(EvacuateOfferPolicy.battery(PowerState(onBattery: false, percent: 5)))
        XCTAssertFalse(EvacuateOfferPolicy.battery(PowerState(onBattery: true, percent: 16)))
        let now = Date()
        XCTAssertTrue(EvacuateOfferPolicy.network([now, now.addingTimeInterval(-300), now.addingTimeInterval(-590)], now: now))
        XCTAssertFalse(EvacuateOfferPolicy.network([now, now.addingTimeInterval(-300), now.addingTimeInterval(-601)], now: now))
    }
}
