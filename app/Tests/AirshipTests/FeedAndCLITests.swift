import XCTest
@testable import Airship

final class FeedAndCLITests: XCTestCase {
    func testFeedFramesBeatsErrorsAndSchema() {
        let frame = Data(#"{"schema":"airship/v1","event":{"type":"host","host":"box-a","ts":1,"data":{"units":[{"name":"x"}]}}}"#.utf8)
        let line = FeedParser.parse(frame)
        guard case .host(let id, let status, let ts) = line else { return XCTFail("Expected host") }
        XCTAssertEqual(id, "box-a"); XCTAssertEqual(status.units?.first?.name, "x"); XCTAssertEqual(ts, 1)
        var diff = FrameDiff(); XCTAssertTrue(diff.isNew(id, status)); XCTAssertFalse(diff.isNew(id, status)); diff.forget(id); XCTAssertTrue(diff.isNew(id, status))
        var later = status; later.ts = 99; later.stale_s = 12; XCTAssertFalse(diff.isNew(id, later), "Volatile clocks are not content")
        later.units?[0].activity = "idle"; XCTAssertTrue(diff.isNew(id, later))
        guard case .beat(let host, _) = FeedParser.parse(Data(#"{"event":{"type":"host_beat","host":"box-a"}}"#.utf8)) else { return XCTFail("Expected beat") }
        XCTAssertEqual(host, "box-a")
        guard case .hostError(_, let error, _) = FeedParser.parse(Data(#"{"event":{"type":"host_error","host":"box-a","error":{"code":"transport","message":"offline"}}}"#.utf8)) else { return XCTFail("Expected error") }
        XCTAssertEqual(error.message, "offline")
        guard case .invalid = FeedParser.parse(Data(#"{"schema":"airship/v2","event":{"type":"host"}}"#.utf8)) else { return XCTFail("Reject schema") }
    }
    func testBackoffAndIntervalSwitchBudget() {
        XCTAssertEqual((0...5).map(Backoff.delay), [1,2,5,10,10,10])
        XCTAssertEqual(IntervalPolicy.desired(visible: true, locked: false), 5)
        XCTAssertEqual(IntervalPolicy.desired(visible: true, locked: true), 15)
        XCTAssertEqual(IntervalPolicy.desired(visible: false, locked: false), 15)
        let now = Date(); XCTAssertEqual(IntervalPolicy.wait(lastRestart: now.addingTimeInterval(-10), now: now), 20)
        XCTAssertEqual(IntervalPolicy.wait(lastRestart: now.addingTimeInterval(-40), now: now), 0)
    }
    func testCLIResolutionAndOperatorEnvironment() {
        let env = ["AIRSHIP_CLI": "/custom/airship", "AIRSHIP_HOME": "/isolated"]
        XCTAssertEqual(Array(CLILocator.candidates(env: env, override: "/override", bundled: nil).prefix(3)), ["/custom/airship", "/override", "/isolated/bin/airship"])
        XCTAssertEqual(CLILocator.locate(env: env, override: "/override", isExecutable: { $0 == "/override" }), "/override")
        let result = CLIArgs.environment(["TMUX": "foreign", "TMUX_PANE": "%1", "AIRSHIP_UNIT": "unit", "PATH": "/bin"])
        XCTAssertEqual(result["AIRSHIP_CLIENT"], "app"); XCTAssertNil(result["TMUX"]); XCTAssertNil(result["TMUX_PANE"]); XCTAssertNil(result["AIRSHIP_UNIT"])
        XCTAssertEqual(CLIArgs.full(["answer", "d", "--operator"], host: "box-a"), ["answer", "d", "--operator", "--host", "box-a", "--json"])
        XCTAssertEqual(CLIArgs.timeout(for: ["host", "add"]), 120); XCTAssertEqual(CLIArgs.timeout(for: ["send"]), 30)
        XCTAssertEqual(CLIArgs.timeout(for: ["status"]), 8); XCTAssertEqual(CLIArgs.timeout(for: ["host", "ls"]), 8)
        XCTAssertEqual(CLIArgs.timeout(for: ["transcript", "worker", "--tail", "200"]), 15)
        XCTAssertEqual(CLIArgs.timeout(for: ["dialog", "worker", "--choose", "1"]), 30); XCTAssertEqual(CLIArgs.timeout(for: ["doctor", "--repair"]), 30)
        XCTAssertEqual(CLIArgs.lane(for: ["status"], host: "box-a", timeout: 8), GateLane(host: "box-a", kind: .read))
        XCTAssertEqual(CLIArgs.lane(for: ["send", "worker", "--host", "box-b"], host: nil, timeout: 30), GateLane(host: "box-b", kind: .action))
        XCTAssertEqual(CLIArgs.lane(for: ["upload", "file"], host: "box-a", timeout: 660), GateLane(host: "box-a", kind: .transfer))
        XCTAssertEqual(CLIArgs.lane(for: ["version"], host: nil, timeout: 8).host, "local")
    }
    func testLastEnvelopeWinsOverProgress() {
        let out = Data("{\"schema\":\"airship/v1\",\"event\":{\"type\":\"phase\"}}\n{\"ok\":false,\"error\":{\"code\":\"frozen\",\"message\":\"work safe\"}}\n".utf8)
        XCTAssertEqual(CLIArgs.envelope(from: out)?.code, "frozen")
    }
    func testRunnerDrainsLargeOutputAndTimeoutKillsChild() async {
        let result = await Shell.run("/bin/sh", ["-c", "i=0; while [ $i -lt 10000 ]; do printf 'stdout line abcdefghijklmnop\\n'; printf 'stderr line abcdefghijklmnop\\n' >&2; i=$((i+1)); done"], timeout: 10)
        XCTAssertTrue(result.ok); XCTAssertGreaterThan(result.out.count, 200000); XCTAssertGreaterThan(result.err.count, 200000)
        let start = Date()
        let timeout = await Shell.run("/bin/sh", ["-c", "trap '' TERM; while :; do :; done"], timeout: 0.1)
        XCTAssertTrue(timeout.timedOut); XCTAssertLessThan(Date().timeIntervalSince(start), 3)
    }
    func testMockNeverSpawnsAndRecordsOperatorFlag() async {
        let mock = MockCLI(fixtures: nil)
        let e = await mock.run(["answer", "d-1", "--text", "verbatim", "--operator"], host: "box-a")
        XCTAssertTrue(e.succeeded); XCTAssertEqual(mock.calls.count, 1); XCTAssertTrue(mock.calls[0].contains("--operator"))
        XCTAssertEqual(MockCLI.fixtureNames(["move", "check", "box-a:worker", "--to", "box-b"]), ["move-check-dest", "move-check", "move"])
    }
    func testRelativeFixtureTimestamps() {
        let v = Fixtures.relativize(.object(["ts": .number(-10), "count": .number(-2)]), now: 100)
        XCTAssertEqual(v["ts"]?.number, 90); XCTAssertEqual(v["count"]?.number, -2)
    }
}
