import XCTest
@testable import Airship

final class ModelTests: XCTestCase {
    private func empty<T: Decodable>(_ type: T.Type) throws -> T { try JSONDecoder().decode(type, from: Data("{}".utf8)) }
    func testAllMissingFieldsDecode() throws {
        _ = try empty(Envelope.self); _ = try empty(HostStatus.self); _ = try empty(Unit.self)
        _ = try empty(OtherPane.self); _ = try empty(Decision.self); _ = try empty(HistoryEntry.self)
        _ = try empty(MoveRecord.self); _ = try empty(Check.self); _ = try empty(InventoryHost.self)
        _ = try empty(Role.self); _ = try empty(ModelEntry.self); _ = try empty(Tier.self)
        _ = try empty(FrameworkSetting.self); _ = try empty(HostEvent.self); _ = try empty(MoveReport.self)
        _ = try empty(HostShow.self); _ = try empty(ModelsDefaults.self)
    }
    func testWrongTypesAndUnknownFieldsAreIgnored() throws {
        let host = try JSONDecoder().decode(HostStatus.self, from: Data(#"{"id":"box-a","units":[{"name":"good","ctx_tokens":"bad"},null,5],"reachable":"wrong","new_field":{"x":true}}"#.utf8))
        XCTAssertEqual(host.id, "box-a"); XCTAssertNil(host.reachable)
        XCTAssertEqual(host.units?.count, 1); XCTAssertNil(host.units?.first?.ctx_tokens)
    }
    func testRecommendationEqualityAndMoving() throws {
        let d = Decision(id: "d", status: "moving", recommendation: " Keep it ")
        XCTAssertTrue(d.isMoving); XCTAssertTrue(d.isRecommended("keep IT")); XCTAssertTrue(d.isRecommended("Keep")); XCTAssertFalse(d.isRecommended("Remove"))
        XCTAssertFalse(Decision().isRecommended(""))
    }
    func testRuntimeDialogKindsAndDragEligibility() {
        XCTAssertTrue(Blocked(kind: "login").terminalOnly); XCTAssertTrue(Blocked(kind: "trust").terminalOnly)
        XCTAssertFalse(Blocked(kind: "permission").terminalOnly)
        XCTAssertTrue(Unit(activity: "idle").isDraggable)
        XCTAssertFalse(Unit(activity: "moving").isDraggable)
        XCTAssertFalse(Unit(activity: "working", move: MoveInfo(state: "active")).isDraggable)
        XCTAssertFalse(Unit(activity: "idle", on_move: "refuse").isDraggable)
    }
    func testVersionFloorAndFrameworkReferences() {
        XCTAssertTrue(Schema.version("1.2.0", atLeast: "1.0.0")); XCTAssertFalse(Schema.version("0.9.9", atLeast: "1.0.0"))
        XCTAssertTrue(Role(name: "build", ref: RoleRef(pattern: "^[0-9]+$")).accepts(ref: "42"))
        XCTAssertFalse(Role(name: "build", ref: RoleRef(pattern: "^[0-9]+$")).accepts(ref: "text"))
    }
    func testCheckGroupingIsStable() {
        let checks = [Check(id: "pass", level: "pass"), Check(id: "warn1", level: "warn"), Check(id: "fail", level: "fail"), Check(id: "wait", status: "wait"), Check(id: "warn2", level: "warn"), Check(id: "info", level: "info")]
        XCTAssertEqual(CheckGrouping.sorted(checks).compactMap(\.id), ["fail", "wait", "warn1", "warn2", "info", "pass"])
    }
    func testSyntheticFixturesDecodeAllActivities() throws {
        let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("Fixtures")
        let lines = try String(contentsOf: root.appendingPathComponent("status.jsonl"), encoding: .utf8).split(separator: "\n")
        var modes = Set<String>(), activities = Set<String>(), moves = Set<String>()
        for line in lines {
            guard case .host(_, let status, _) = FeedParser.parse(Data(line.utf8)).0 else { return XCTFail("Invalid fixture") }
            if let mode = status.permissions?.mode { modes.insert(mode) }
            for u in status.units ?? [] { if let activity = u.activity { activities.insert(activity) } }
            for m in status.moves ?? [] { if let state = m.state { moves.insert(state) } }
        }
        XCTAssertEqual(modes, ["ask", "auto", "unattended"])
        XCTAssertEqual(activities, Set(Activity.allCases.map(\.rawValue)))
        XCTAssertEqual(moves, ["frozen", "rolled_back", "release_pending"])
    }
}
