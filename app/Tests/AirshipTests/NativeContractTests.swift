import XCTest
@testable import Airship

final class NativeContractTests: XCTestCase {
    func testResyncAndAnsweredHostFailures() {
        guard case .resync = FeedParser.parse(Data(#"{"schema":"airship/v1","command":"status","event":{"type":"resync_required"}}"#.utf8)).0 else { return XCTFail("resync") }
        let bytes = Data(#"{"schema":"airship/v1","command":"status","event":{"type":"host_error","host":"box-a","reachable":true,"error":{"kind":"refused","code":"version_skew","message":"Upgrade peer"}}}"#.utf8)
        guard case .hostError(let id, let error, _) = FeedParser.parse(bytes).0 else { return XCTFail("host error") }
        XCTAssertEqual(id, "box-a")
        XCTAssertEqual(error.kind, "refused")
        XCTAssertEqual(error.reachable, true)
        guard case .failure(let failure) = TranscriptParser.parse(Data(#"{"schema":"airship/v1","ok":false,"error":{"code":"cursor_expired"}}"#.utf8)) else { return XCTFail("transcript resync") }
        XCTAssertEqual(failure.code, "cursor_expired")
        XCTAssertEqual(failure.error?.details?["resync"]?.bool, true)
    }

    @MainActor func testPartialStatusAndResyncPreserveVisibleRows() {
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        defer { store.shutdown() }
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [Unit(name: "worker")]), ts: 1))
        store.apply(.hostError(id: "box-a", error: BriefError(code: "version_skew", reachable: true), ts: 2))
        XCTAssertEqual(store.frames["box-a"]?.reachable, true)
        XCTAssertEqual(store.frames["box-a"]?.units?.first?.name, "worker")
        store.apply(.resync)
        XCTAssertNil(store.lastSeen["box-a"])
        XCTAssertEqual(store.frames["box-a"]?.units?.first?.name, "worker")
        let partial = Envelope(schema: Schema.id, ok: false, data: .object(["hosts": .array([.object(["id": .string("box-b"), "reachable": .bool(false)])])]), error: CLIError(kind: "partial", code: "partial"))
        store.apply(.final(partial))
        XCTAssertEqual(store.frames["box-b"]?.reachable, false)
    }

    func testAttachPlanQuotesArgvAndHonorsEnvironment() throws {
        let bytes = Data(#"{"argv":["tmux","-S","/fixture/socket name","attach-session","-t","%2"],"env":{"TMUX":null,"MODE":"a'b $(value)"},"cwd":"/fixture/work space"}"#.utf8)
        let plan = try JSONDecoder().decode(AttachPlan.self, from: bytes)
        let command = try XCTUnwrap(plan.command)
        XCTAssertTrue(command.contains("unset TMUX"))
        XCTAssertTrue(command.contains("cd '/fixture/work space' || exit 1"))
        XCTAssertTrue(command.contains("export MODE='a'\\''b $(value)'"))
        XCTAssertTrue(command.contains("exec tmux -S '/fixture/socket name' attach-session -t %2"))
        for invalid in [#"{"argv":[]}"#, #"{"argv":["tool"],"env":{"BAD;KEY":"value"}}"#, #"{"argv":["tool"],"cwd":"relative"}"#] {
            XCTAssertNil(try JSONDecoder().decode(AttachPlan.self, from: Data(invalid.utf8)).command)
        }
    }

    func testFlagLikeAttachmentValuesDoNotConsumeGlobalFlags() {
        for flag in ["--attach", "--attach-range", "--attachment", "--prompt-file", "--set", "--tag"] {
            let argv = CLIArgs.full(["send", "worker", flag, "--json"], host: "box-a")
            XCTAssertEqual(argv, ["send", "worker", flag + "=--json", "--host", "box-a", "--json"])
        }
    }

    func testLostMutationRetainsOperationInspection() {
        let result = ShellResult(status: -2, out: Data(), err: "operation: op-synthetic\n", timedOut: true)
        let failure = CLIArgs.missingResult(result, args: ["answer", "d-synthetic"])
        XCTAssertEqual(failure.code, "operation_outcome_unknown")
        XCTAssertEqual(failure.error?.hint, "airship operation show op-synthetic")
        XCTAssertEqual(CLIArgs.missingResult(result, args: ["status"]).code, "timeout")
    }
}
