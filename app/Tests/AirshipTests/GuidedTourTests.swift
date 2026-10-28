import XCTest
@testable import Airship

final class GuidedTourTests: XCTestCase {
    @MainActor func testZeroUnitTourNeverCallsCLIAndRestoresPalette() {
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        store.onboarding = nil
        let cli = MockCLI(fixtures: nil)
        store.cli = cli
        store.paletteQuery = "saved query"
        let tour = GuidedTour()
        tour.start(store)
        XCTAssertEqual(tour.step, 0)
        XCTAssertTrue(store.units.isEmpty)
        tour.go(2, store)
        XCTAssertTrue(store.paletteOpen)
        XCTAssertEqual(store.paletteQuery, "")
        tour.go(1, store)
        XCTAssertFalse(store.paletteOpen)
        tour.go(5, store)
        XCTAssertEqual(store.settingsTab, "Appearance")
        tour.go(6, store)
        XCTAssertNil(tour.step)
        XCTAssertEqual(store.paletteQuery, "saved query")
        XCTAssertFalse(store.paletteOpen)
        XCTAssertEqual(store.settingsTab, "General")
        XCTAssertTrue(cli.calls.isEmpty)
        store.shutdown()
    }

    @MainActor func testEveryTourStopHasAPreviewAndPaletteAlwaysOffersTour() {
        let names = Set(PreviewWindow.screens.map(\.name))
        for stop in ["sidebar", "new", "palette", "terminal", "details", "appearance"] {
            XCTAssertTrue(names.contains("tour-" + stop))
        }
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        store.onboarding = nil
        store.inventory = [InventoryHost(id: "box-a")]
        store.frames["box-a"] = HostStatus(id: "box-a", units: [Unit(name: "worker")])
        XCTAssertTrue(Palette.commands(store).contains { $0.id == "tour" })
        store.shutdown()
    }

    @MainActor func testBackFromAppearanceReturnsToMainAndFinishRestoresOriginalSettings() {
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        store.onboarding = nil
        let cli = MockCLI(fixtures: nil)
        store.cli = cli
        store.settingsOpen = true
        store.settingsTab = "Defaults"
        let tour = GuidedTour()
        tour.start(store)
        tour.go(5, store)
        // Mock previews host Settings in their snapshot window; simulate the real window state.
        store.settingsOpen = true
        tour.go(4, store)
        XCTAssertFalse(store.settingsOpen)
        XCTAssertEqual(tour.step, 4)
        tour.finish(store)
        XCTAssertTrue(store.settingsOpen)
        XCTAssertEqual(store.settingsTab, "Defaults")
        XCTAssertTrue(cli.calls.isEmpty)
        store.shutdown()
    }

    func testSelfTestPreservesPartialFailureResults() throws {
        let data = Data(#"{"steps":[{"name":"start lane","ok":true,"ms":12},{"name":"verify delivery","ok":false,"detail":"Timed out"}]}"#.utf8)
        let result = try JSONDecoder().decode(SelfTestResult.self, from: data)
        XCTAssertEqual(result.steps.count, 2)
        XCTAssertFalse(result.steps[1].ok)
        XCTAssertEqual(result.steps[1].detail, "Timed out")
    }
}
