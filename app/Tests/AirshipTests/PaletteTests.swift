import XCTest
@testable import Airship

final class PaletteTests: XCTestCase {
    func testFuzzyRankAndNoUnrelatedMatch() {
        XCTAssertGreaterThan(PaletteScoring.score("plan", title: "planner", rest: ""), PaletteScoring.score("plan", title: "Open planner", rest: ""))
        XCTAssertEqual(PaletteScoring.score("rpc", title: "Restart product", rest: ""), 25)
        XCTAssertEqual(PaletteScoring.score("unattended", title: "Permissions", rest: "unattended modes"), 40)
        XCTAssertEqual(PaletteScoring.score("qzx", title: "Open terminal", rest: "unit"), 0)
    }
    private func cmd(_ id: String, _ group: String) -> PaletteCommand { PaletteCommand(id: id, group: group, title: id, run: {}) }

    func testGroupingKeepsFirstAppearanceOrder() {
        let rows = PaletteLayout.grouped([cmd("a", "Units"), cmd("b", "Hosts"), cmd("c", "Units"), cmd("d", "Go")])
        XCTAssertEqual(rows.map(\.id), ["a", "c", "b", "d"])
        XCTAssertEqual(PaletteLayout.headerCount(rows), 3)
    }
    func testRecentsLeadAndResolveOnlyKnownIds() {
        let all = [cmd("a", "Units"), cmd("b", "Hosts"), cmd("c", "Go")]
        let rows = PaletteLayout.withRecents(all, all: all, recents: ["c", "gone", "a", "c"])
        XCTAssertEqual(rows.map(\.id), ["c", "a", "b"])
        XCTAssertEqual(rows.prefix(2).map(\.group), ["Recent", "Recent"])
    }
    func testRecordingDedupesAndCapsAtFive() {
        var r: [String] = []
        for id in ["1", "2", "3", "4", "5", "6", "3"] { r = PaletteLayout.recording(id, in: r) }
        XCTAssertEqual(r, ["3", "6", "5", "4", "2"])
    }
    func testRecentsStoreIgnoresInvalidValue() {
        let d = UserDefaults(suiteName: "PaletteTests-\(UUID().uuidString)")!
        XCTAssertEqual(PaletteLayout.loadRecents(d), [])
        d.set("nope", forKey: PaletteLayout.recentsKey)
        XCTAssertEqual(PaletteLayout.loadRecents(d), [])
        d.set(["a", 3, "b"] as [Any], forKey: PaletteLayout.recentsKey)
        XCTAssertEqual(PaletteLayout.loadRecents(d), ["a", "b"])
        PaletteLayout.saveRecents(["x"], d)
        XCTAssertEqual(PaletteLayout.loadRecents(d), ["x"])
    }
    func testListHeightIsMinOfContentAndAvailable() {
        XCTAssertEqual(PaletteLayout.listHeight(content: 200, available: 500), 200)
        XCTAssertEqual(PaletteLayout.listHeight(content: 900, available: 400), 400)
    }
}
