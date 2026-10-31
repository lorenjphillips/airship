import XCTest
@testable import Airship

final class ProgrammaticSessionTests: XCTestCase {
    @MainActor private func store(_ unit: Airship.Unit) -> AirshipStore {
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        store.inventory = [InventoryHost(id: "host-a")]
        store.frames = ["host-a": HostStatus(id: "host-a", units: [unit])]
        store.cli = MockCLI(fixtures: nil)
        return store
    }

    @MainActor func testCommandSelectionKeepsNativeDetail() {
        let store = store(Unit(name: "check", role: "lane", kind: "command", activity: "working"))
        defer { store.shutdown() }
        store.openTerminal("host-a", "check")
        XCTAssertNotEqual(store.terminalModes[store.terminal!.id], true)
        XCTAssertFalse(store.canCompose(store.terminal!))
        XCTAssertEqual((store.cli as? MockCLI)?.calls.count, 0)
    }

    @MainActor func testTakeoverIsRequiredAndExpiresWithSession() {
        let store = store(Unit(name: "worker", role: "agent", runtime: "stub", activity: "working", session_id: "first", parent: "coordinator"))
        defer { store.shutdown() }
        store.openTerminal("host-a", "worker")
        let target = store.terminal!
        store.chat.draft = "Keep this draft"
        XCTAssertFalse(store.canCompose(target))
        store.chat.send(target, store: store)
        store.chat.interrupt(target, store: store)
        store.chat.changeQueue("remove", target: target, store: store)
        XCTAssertEqual((store.cli as? MockCLI)?.calls.count, 0)
        XCTAssertEqual(store.chat.draft, "Keep this draft")
        store.takenOver.insert(store.takeoverKey(target))
        XCTAssertTrue(store.canCompose(target))
        store.frames["host-a"]?.units?[0].session_id = "second"
        XCTAssertFalse(store.canCompose(target))
        store.takenOver.insert(store.takeoverKey(target))
        store.frames["host-a"]?.units?[0].activity = "done"
        XCTAssertFalse(store.canCompose(target))
    }
}
