import XCTest
@testable import Airship

final class UsageTests: XCTestCase {
    func testFreshPercentExpiresWithoutNewFeedFrame() throws {
        let now = Date(timeIntervalSince1970: 2000000000)
        let data = Data(#"{"id":"session","used_percent":94,"reported_used_percent":94,"resets_at":2000000600,"observed_at":1999999970,"freshness":"fresh","state":"fresh"}"#.utf8)
        let window = try JSONDecoder().decode(UsageWindow.self, from: data)
        XCTAssertEqual(window.currentPercent(at: now), 94)
        XCTAssertNil(window.currentPercent(at: now.addingTimeInterval(601)))
        XCTAssertNil(window.currentPercent(at: now.addingTimeInterval(901)))
        var stale = window
        stale.freshness = "stale"
        XCTAssertNil(stale.currentPercent(at: now))
        var invalid = window
        invalid.used_percent = 101
        XCTAssertNil(invalid.currentPercent(at: now))
    }

    func testUsageDecodeToleratesMissingFieldsAndResetPassed() throws {
        let status = try JSONDecoder().decode(HostStatus.self, from: Data(#"{"id":"studio","usage":{"accounts":[{"runtime":"example","windows":[{"state":"reset_passed","used_percent":100}]}]}}"#.utf8))
        let window = try XCTUnwrap(status.usage?.accounts?.first?.windows?.first)
        XCTAssertNil(window.currentPercent(at: Date()))
        XCTAssertNil(status.usage?.tokens)
        let oldStatus = try JSONDecoder().decode(HostStatus.self, from: Data(#"{"id":"studio"}"#.utf8))
        XCTAssertNil(oldStatus.usage)
    }

    func testSyntheticUsageFixtureStates() throws {
        let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("Fixtures")
        for state in ["healthy", "near-limit", "exhausted", "unknown", "reset-passed", "stale"] {
            let data = try Data(contentsOf: root.appendingPathComponent("usage-\(state).json"))
            var envelope = try JSONDecoder().decode(Envelope.self, from: data)
            envelope.data = envelope.data.map { Fixtures.relativize($0) }
            let host = try XCTUnwrap(envelope.data(as: UsageData.self)?.hosts?.first)
            let window = host.accounts?.first?.windows?.first
            if ["unknown", "reset-passed", "stale"].contains(state) {
                XCTAssertNil(window?.currentPercent(at: Date()), state)
            } else {
                XCTAssertNotNil(window?.currentPercent(at: Date()), state)
            }
        }
    }
}
