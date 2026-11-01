import XCTest
@testable import Airship

final class ActionTests: XCTestCase {
    func testMoveArgvEveryCombinationAndReadiness() {
        let pending = PendingMove(source: MoveSource(host: "box-a", name: "worker"), to: "box-b")
        for when in ["idle", "now"] {
            for leave in [Set<String>(), Set(["submodule.x", "file.y"])] {
                for waits in [false, true] {
                    let report = MoveReport(verdict: waits ? "wait" : "ok", checks: waits ? [Check(level: "wait")] : [])
                    let state = MoveSheetState(pending: pending, when: when, leave: leave, report: report)
                    let argv = state.argv()
                    XCTAssertEqual(Array(argv.prefix(6)), ["move", "box-a:worker", "--to", "box-b", "--when", when])
                    XCTAssertEqual(argv.contains("--after-blockers"), waits)
                    XCTAssertFalse(argv.contains("--operator"))
                    XCTAssertEqual(argv.contains("--leave"), !leave.isEmpty)
                    if !leave.isEmpty { XCTAssertTrue(argv.contains("file.y,submodule.x")) }
                    XCTAssertEqual(argv.last, "--detach"); XCTAssertTrue(state.canMove)
                }
            }
        }
        var s = MoveSheetState(pending: pending)
        XCTAssertFalse(s.canMove)
        s.report = MoveReport(verdict: "fail", checks: [Check(id: "submodule.x", level: "fail", leavable: true)])
        XCTAssertFalse(s.canMove); s.leave = ["submodule.x"]; XCTAssertTrue(s.canMove)
        s.report?.checks?.append(Check(id: "dest.runtime", level: "fail", leavable: false)); XCTAssertFalse(s.canMove)
    }
    func testDragPayloadRoundTripAndMalformedPayloads() {
        let source = MoveSource(host: "box-a", name: "default:%2")
        XCTAssertEqual(MoveSource.decode(source.payload), source)
        let bound = MoveSource(host: "box-a", name: "worker", unitID: "immutable-unit")
        XCTAssertEqual(MoveSource.decode(bound.payload), bound)
        for bad in ["random", "airship-move\t\tfoo", "airship-move\thost\t", "airship-move\thost\tname\textra"] { XCTAssertNil(MoveSource.decode(bad)) }
        for bad in ["airship-move-v2\thost\tname", "airship-move-v2\thost\tname\t", "airship-move-v2\thost\tname\tunit\textra"] { XCTAssertNil(MoveSource.decode(bad)) }
    }
    func testPermissionsTypedConfirmationDryRunAndPhrases() {
        XCTAssertEqual(PermissionMode.unattended.label, "Full Access")
        XCTAssertEqual(PermissionMark.label("unattended"), "Full Access")
        for mode in PermissionMode.allCases {
            var change = PermissionChange(host: "box-a", mode: mode, apply: "idle")
            XCTAssertEqual(change.canConfirm, mode == .ask)
            change.typed = "box-b"; XCTAssertEqual(change.canConfirm, mode == .ask)
            change.typed = "box-a"; XCTAssertTrue(change.canConfirm)
            let argv = change.argv()
            XCTAssertEqual(argv.contains("--confirm"), mode != .ask)
            if mode != .ask { XCTAssertTrue(argv.contains("\(mode.rawValue) box-a")) }
            XCTAssertFalse(change.argv(dryRun: true).contains("--confirm")); XCTAssertTrue(change.argv(dryRun: true).contains("--dry-run"))
        }
        XCTAssertEqual(PermissionMode.apply(from: "unattended", to: .ask), "idle")
        XCTAssertEqual(PermissionMode.apply(from: "ask", to: .unattended), "next-restart")
    }
    func testModelAndCreateArgv() {
        let model = ModelSelection(model: "example-model", effort: "high", context: "280k")
        XCTAssertEqual(model.unitArgv("planner", apply: "idle"), ["set", "planner", "--model", "example-model", "--provider", "", "--effort", "high", "--ctx-limit", "280k", "--apply", "idle"])
        XCTAssertTrue(ModelSelection().flags.isEmpty)
        let agent = CreateState(name: "agent-1", host: "box-a", cwd: "/home/you/example", prompt: "  Keep spacing\n", worktree: true, model: model)
        XCTAssertTrue(agent.argv().contains("--worktree")); XCTAssertTrue(agent.argv().contains("  Keep spacing\n"))
        let lane = CreateState(kind: "lane", host: "auto", role: "build", ref: "42", tier: "balanced", flags: ["draft"])
        XCTAssertEqual(lane.argv(), ["lane", "build", "42", "--host", "auto", "--tier", "balanced", "--draft"])
        let command = CreateState(kind: "lane", name: "check", command: ["/usr/bin/true", "--flag"])
        XCTAssertEqual(command.argv(), ["lane", "run", "check", "--host", "local", "--json", "--", "/usr/bin/true", "--flag"])
        XCTAssertEqual(ModelSelection.configKey(runtime: "codex", role: "agent", field: "model"), "models.codex.agent.model")
        XCTAssertEqual(ModelSelection.configKey(runtime: "claude", role: "default", field: "effort"), "models.claude.default.effort")
    }
    func testContextOnlyChangeDoesNotRequestModelRestart() {
        let original = ModelSelection(model: "example-model", effort: "high", context: "280000")
        var changed = original; changed.context = "350000"
        XCTAssertEqual(changed.unitArgv("planner", apply: "idle", previous: original), ["set", "planner", "--ctx-limit", "350000", "--apply", "idle"])
        XCTAssertTrue(original.changedFlags(from: original).isEmpty)
    }
    func testDefaultContextPreservesNativeAndConfiguredLimits() {
        let native = DefaultContextSelection.initial(runtime: "codex", defaults: DefaultRow(ctx_window: 400000))
        XCTAssertEqual(DefaultContextSelection.argv(runtime: "codex", context: native.context, percent: native.percent), ["models", "ctx", "codex", "auto"])
        let derived = DefaultContextSelection.initial(runtime: "claude", defaults: DefaultRow(ctx_window: 400000, ctx_limit: 280000, sources: ["ctx_limit": "derived:70%"]))
        XCTAssertEqual(DefaultContextSelection.argv(runtime: "claude", context: derived.context, percent: derived.percent), ["models", "ctx", "claude", "70%"])
        let absolute = DefaultContextSelection.initial(runtime: "codex", defaults: DefaultRow(ctx_limit: 350000, sources: ["ctx_limit": "config:context.codex.limit"]))
        XCTAssertEqual(DefaultContextSelection.argv(runtime: "codex", context: absolute.context, percent: absolute.percent), ["models", "ctx", "codex", "350000"])
    }
    func testAttachUsesCLIAndQuotesArguments() {
        let target = TermTarget(host: "box-a", target: "default:%2", title: "scratch")
        XCTAssertEqual(CLIArgs.full(AttachPlan.arguments(for: target), host: target.host), ["attach", "default:%2", "--dry-run", "--host", "box-a", "--json"])
        XCTAssertEqual(Shell.q("a'b $(x)"), "'a'\\''b $(x)'")
    }
    func testShellUsesSeparateIdentityAndCLIFlag() {
        let agent = TermTarget(host: "host-a", target: "worker", title: "worker")
        let shell = TermTarget(host: "host-a", target: "worker", title: "worker", isShell: true)
        XCTAssertNotEqual(agent.id, shell.id)
        XCTAssertEqual(AttachPlan.arguments(for: shell), ["attach", "worker", "--shell", "--dry-run"])
    }
    func testQueuedAnswersPersistVerbatimAndReplaceByID() throws {
        let dir = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"] ?? NSTemporaryDirectory(), isDirectory: true).appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        let url = dir.appendingPathComponent("answers.json")
        let q = AnswerQueue(url: url)
        let a = QueuedAnswer(id: "d-test", host: "box-a", text: "  exact answer\nwith trailing space  ", accept: false)
        q.put(a)
        XCTAssertEqual(AnswerQueue(url: url).items, [a])
        XCTAssertEqual(a.argv, ["answer", "d-test", "--text", a.text!, "--operator"])
        q.put(QueuedAnswer(id: a.id, host: "box-b", text: nil, accept: true)); XCTAssertEqual(q.items.count, 1)
        XCTAssertEqual(q.items[0].argv, ["answer", "d-test", "--accept", "--operator"])
        q.remove(a.id); XCTAssertTrue(AnswerQueue(url: url).items.isEmpty)
    }
    func testNotificationDedupeAndRoundTrip() throws {
        var ledger = NotificationLedger()
        XCTAssertTrue(ledger.take(host: "box-a", seq: 2)); XCTAssertFalse(ledger.take(host: "box-a", seq: 1)); XCTAssertFalse(ledger.take(host: "box-a", seq: 2)); XCTAssertTrue(ledger.take(host: "box-b", seq: 2))
        XCTAssertTrue(ledger.take(key: "frozen")); XCTAssertFalse(ledger.take(key: "frozen"))
        var loaded = try JSONDecoder().decode(NotificationLedger.self, from: JSONEncoder().encode(ledger))
        XCTAssertFalse(loaded.take(host: "box-a", seq: 2)); XCTAssertFalse(loaded.take(key: "frozen"))
        XCTAssertNotEqual(NotificationLedger.laneKey(host: "box-a", unit: "x", started: 1), NotificationLedger.laneKey(host: "box-a", unit: "x", started: 2))
    }
}
