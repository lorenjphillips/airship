import XCTest
@testable import Airship

private final class HardeningCLI: CLIRunner, @unchecked Sendable {
    var path: String? = "/mock/airship"
    var reply = Envelope.success()
    var replies: [Envelope] = []
    var byCommand: [String: Envelope] = [:]
    var calls: [[String]] = []
    var duringRun: (() -> Void)?
    private let lock = NSLock()
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        lock.withLock {
            calls.append(CLIArgs.full(args, host: host)); duringRun?()
            if let keyed = byCommand[args.first ?? ""] { return keyed }
            return replies.isEmpty ? reply : replies.removeFirst()
        }
    }
    func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { reply }
}

final class HardeningTests: XCTestCase {
    @MainActor func testFirstRunGatePrecedenceAndMissingCLI() async {
        let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        let cli = HardeningCLI(); s.cli = cli; cli.path = nil
        await s.launch()
        XCTAssertEqual(s.onboarding, 1); XCTAssertTrue(cli.calls.isEmpty)
        cli.path = "/mock/airship"
        cli.reply = .success(.object(["version": .string("0.9.0"), "schema": .string(Schema.id)]))
        await s.launch()
        XCTAssertEqual(s.onboarding, 2)
        let version = Envelope.success(.object(["version": .string(Schema.minCLI), "schema": .string(Schema.id)]))
        cli.reply = .success()
        cli.byCommand = ["version": version, "doctor": .success(.object(["checks": .array([
            .object(["id": .string("init.missing"), "level": .string("fail")]),
            .object(["id": .string("tmux.missing"), "level": .string("fail")])])]))]
        await s.launch()
        XCTAssertEqual(s.onboarding, 3)
        cli.byCommand = ["version": version, "doctor": .success(.object(["checks": .array([
            .object(["id": .string("init.missing"), "level": .string("fail")])])]))]
        await s.launch()
        XCTAssertEqual(s.onboarding, 4)
        s.shutdown()
    }

    func testExtremeOptionalValuesDoNotTrapFormatting() {
        XCTAssertFalse(JSONValue.number(1e100).display.isEmpty)
        XCTAssertEqual(Fmt.elapsed(since: -1e100), "unknown")
        XCTAssertEqual(Fmt.clock(1e100), "")
    }

    func testPermissionTighteningAndPreviewMustMatch() {
        var change = PermissionChange(host: "box-a", mode: .auto, previous: "unattended")
        XCTAssertTrue(change.canConfirm)
        XCTAssertFalse(change.argv().contains("--confirm"), "A stale tightening preview must not authorize a later loosening")
        XCTAssertFalse(change.samePolicy(as: nil))
        let preview = change
        XCTAssertTrue(change.samePolicy(as: preview))
        change.apply = "now"
        XCTAssertFalse(change.samePolicy(as: preview))
        change = PermissionChange(host: "box-a", mode: .unattended, previous: "auto")
        XCTAssertFalse(change.canConfirm)
        change.typed = "box-a"
        XCTAssertTrue(change.canConfirm)
    }

    @MainActor func testForeignDialogAdoptsBeforeAnswerAndStopsOnAdoptFailure() async {
        let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        let cli = HardeningCLI(); s.cli = cli
        cli.replies = [.success(.object(["unit": .object(["name": .string("adopted-worker")])])), .success()]
        let blocked = Blocked(kind: "permission", fingerprint: "current-dialog")
        await s.chooseDialog(host: "box-a", target: "default:%2", blocked: blocked, choice: 2, adoptFirst: true)
        XCTAssertEqual(Array(cli.calls[0].prefix(3)), ["adopt", "default:%2", "--in-place"])
        XCTAssertEqual(Array(cli.calls[1].prefix(4)), ["dialog", "adopted-worker", "--choose", "2"])
        XCTAssertTrue(cli.calls[1].contains("current-dialog")); XCTAssertTrue(cli.calls[1].contains("--operator"))
        cli.calls = []; cli.reply = .local("not_managed", "cannot adopt")
        await s.chooseDialog(host: "box-a", target: "default:%2", blocked: blocked, choice: 2, adoptFirst: true)
        XCTAssertEqual(cli.calls.count, 1)
        s.shutdown()
    }

    func testDefaultSelectionWritesExplicitNullThroughConfigSet() {
        XCTAssertEqual(ModelSelection.defaultArgv(runtime: "codex", role: "lane", field: "model", value: ""),
                       ["config", "set", "models.codex.lane.model", "null"])
    }

    @MainActor func testRemovedHostDoesNotSurviveInCachedFrames() async {
        let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        let cli = HardeningCLI(); s.cli = cli
        s.inventory = [InventoryHost(id: "box-a"), InventoryHost(id: "box-b")]
        s.frames["box-b"] = HostStatus(id: "box-b", units: [Unit(name: "worker")])
        cli.reply = .success(.object(["hosts": .array([.object(["id": .string("box-a")])])]))
        await s.reloadInventory()
        XCTAssertEqual(s.hosts, ["box-a"])
        XCTAssertNil(s.frames["box-b"])
        s.shutdown()
    }

    @MainActor func testSlowFeedDoesNotMarkHealthyHostStaleBetweenFrames() {
        let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        s.feedUp = true; s.visibility(false)
        let now = Date(); s.lastSeen["box-a"] = now
        XCTAssertTrue(s.isStale("box-a", now: now))
        s.frames["box-a"] = HostStatus(id: "box-a", reachable: true)
        XCTAssertFalse(s.isStale("box-a", now: now.addingTimeInterval(16)))
        XCTAssertTrue(s.isStale("box-a", now: now.addingTimeInterval(31)))
        s.shutdown()
    }

    @MainActor func testAnswerFindsOpenDestinationDespiteMovingSourceCopy() async {
        let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        let cli = HardeningCLI(); s.cli = cli
        s.inventory = [InventoryHost(id: "box-a"), InventoryHost(id: "box-b")]
        s.frames["box-a"] = HostStatus(decisions: [Decision(id: "d-test", status: "moving")])
        s.frames["box-b"] = HostStatus(decisions: [Decision(id: "d-test", status: "open")])
        s.answers.put(QueuedAnswer(id: "d-test", host: "box-a", text: "  exact\n", accept: false))
        await s.retryAnswers()
        XCTAssertEqual(cli.calls.count, 1)
        XCTAssertTrue(cli.calls[0].contains("box-b"))
        XCTAssertTrue(cli.calls[0].contains("  exact\n"))
        XCTAssertTrue(s.answers.items.isEmpty)
        s.shutdown()
    }

    @MainActor func testInFlightAnswerDoesNotRemoveReplacement() async {
        let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        let cli = HardeningCLI(); s.cli = cli
        s.frames["box-a"] = HostStatus(decisions: [Decision(id: "d-test", status: "open")])
        s.answers.put(QueuedAnswer(id: "d-test", host: "box-a", text: "first", accept: false))
        let replacement = QueuedAnswer(id: "d-test", host: "box-a", text: "replacement", accept: false)
        cli.duringRun = { s.answers.put(replacement) }
        await s.retryAnswers()
        XCTAssertEqual(s.answers.items, [replacement])
        s.shutdown()
    }

    func testQueueReportsPersistenceFailure() throws {
        let dir = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"] ?? NSTemporaryDirectory(), isDirectory: true).appendingPathComponent(UUID().uuidString)
        try Data().write(to: dir)
        defer { try? FileManager.default.removeItem(at: dir) }
        let queue = AnswerQueue(url: dir.appendingPathComponent("answers.json"))
        XCTAssertFalse(queue.put(QueuedAnswer(id: "d-test", host: "box-a", text: "keep", accept: false)))
        XCTAssertEqual(queue.items.first?.text, "keep")
    }

    @MainActor func testAnsweredDecisionsDoNotRemainInInbox() {
        let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        s.frames["box-a"] = HostStatus(decisions: [Decision(id: "d-done", status: "answered"), Decision(id: "d-open", status: "open")])
        XCTAssertEqual(s.decisions.compactMap { $0.1.id }, ["d-open"])
        s.shutdown()
    }
}
