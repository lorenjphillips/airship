import XCTest
@testable import Airship

final class UsageTests: XCTestCase {
    func testPlanRowsComeFromTheAccountsSnapshot() {
        let now: Double = 2000000000
        var snapshot = LaunchSnapshot()
        snapshot.accounts = ["studio": [
            RuntimeAccount(id: "codex:work", runtime: "codex", name: "work", signed_in: true, plan: "pro",
                           windows: [AccountWindow(id: "5h", used_percent: 61, resets_at: now + 7800, window_minutes: 300, observed_at: now - 7200, state: "fresh")]),
            RuntimeAccount(id: "claude:default", runtime: "claude", name: "default", default: true, signed_in: false)]]
        let rows = UsageSummary.accounts(snapshot, hosts: ["studio"])
        XCTAssertEqual(rows.map(\.runtime), ["claude", "codex"])
        XCTAssertEqual(rows[0].note(at: now), .signedOut)
        XCTAssertEqual(rows[1].windows[0].detail(at: now), "resets in 2h 10m · read 2h ago")
        XCTAssertEqual(rows[1].note(at: now), .stale)
        XCTAssertEqual(UsageSummary.title(rows, at: now), "Usage · 61% · 2h ago")
        XCTAssertEqual(rows[1].windows[0].percent(at: now + 8000), 0)
    }
}
