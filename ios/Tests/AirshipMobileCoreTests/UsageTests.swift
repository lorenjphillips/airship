import Foundation
@testable import AirshipMobileCore

@MainActor
final class UsageTests {
    private let now = Date(timeIntervalSince1970: 10000)

    func testClock() throws {
        func window(_ observed: Double?, used: Double? = 100, state: String? = nil) -> UsageWindow {
            UsageWindow(id: "5h", used_percent: used, observed_at: observed, resets_at: 10100, state: state)
        }
        for observed in [9100.0, 10060] {
            try expectEqual(window(observed).reading(at: now).phase, .current)
        }
        for reading in [window(9099), window(10061), window(9900, state: "stale")] {
            try expectEqual(reading.reading(at: now).phase, .stale)
            try expectEqual(reading.reading(at: now).percent, 100)
        }
        for reading in [window(nil), window(9900, used: 101), window(9900, used: nil), window(9900, state: "unknown")] {
            try expectEqual(reading.reading(at: now).phase, .unknown)
            try expectNil(reading.reading(at: now).percent)
        }
        let reset = try require(window(9999).reset)
        try expectEqual(window(9999).reading(at: reset).phase, .reset)
        try expectNil(window(9999).reading(at: reset).percent)
        try expectNil(window(9999, state: "reset_passed").reading(at: now).percent)
        let full = UsageAccount(id: "r:a", runtime: "r", name: "a", plan: "Studio", signed_in: true,
                                exhausted_until: 10100, windows: [window(9999)])
        try expectTrue(full.status(at: now).hasPrefix("Exhausted until"))
        try expectEqual(full.status(at: reset), "Signed in")
        try expectEqual(full.title, "r · a · Studio")
    }

    func testIncompleteReport() throws {
        func read(_ windows: String, until: Int? = nil, complete: Bool = false) throws -> ReadResult<ReportData> {
            let limit = until.map(String.init) ?? "null"
            let raw = #"{"complete":\#(complete),"accounts":[{"id":"r:a","runtime":"r","exhausted_until":\#(limit),"windows":[\#(windows)]}]}"#
            return ReadResult(value: try JSONDecoder().decode(ReportData.self, from: Data(raw.utf8)),
                              warnings: [], partial: nil, capabilities: [])
        }
        let time = now.timeIntervalSince1970
        let day = #"{"id":"5h","used_percent":99,"observed_at":9900,"resets_at":10100}"#
        let week = #"{"id":"7d","used_percent":40,"observed_at":9950,"resets_at":20000}"#
        var report = UsageReport()
        report.update(.accounts, try read(day, until: 10100, complete: true), at: time)
        try expectEqual(report.issues, [])
        report.update(.accounts, try read(week), at: time)
        try expectEqual(report.issues, ["Accounts incomplete or stale"])
        try expectEqual(report.accounts?.first?.limits.map(\.id), ["7d", "5h"])
        try expectEqual(report.accounts?.first?.exhausted_until, 10100)
        report.update(.accounts, try read(week, complete: true), at: time)
        try expectEqual(report.issues, [])
        try expectEqual(report.accounts?.first?.limits.count, 1)
        try expectNil(report.accounts?.first?.exhausted_until)
    }

    func testReports() async throws {
        let groups = LockedBox(#"["usage","providers"]"#)
        let partial = LockedBox(false)
        let transport = RecordingTransport { request in
            let west = request.url?.query == "host=west"
            let host = west ? "west" : "east"
            switch request.url?.path {
            case "/v1/status":
                let rows = #"{"hosts":[{"id":"east","reachable":true},{"id":"west","reachable":true}]}"#
                return reply(request, payload: rows, groups: groups.get())
            case "/v1/decisions": return reply(request, payload: decisionsFixture)
            case "/v1/usage/accounts":
                let used = west ? 40 : partial.get() ? 100 : 70
                let row = #"{"id":"r:a","runtime":"r","windows":[{"id":"5h","used_percent":\#(used),"observed_at":9999}]}"#
                return reply(request, payload: "{\"accounts\":[\(row)]}", ok: !partial.get(),
                             error: partial.get() ? #"{"kind":"partial"}"# : nil, command: "accounts ls", host: host)
            case "/v1/usage":
                let payload = #"{"scope":"retained_sessions","tokens":\#(west ? 10 : 20),"tokens_complete":false}"#
                return reply(request, payload: payload, host: partial.get() ? "west" : host)
            case "/v1/providers":
                let payload = #"{"providers":[{"id":"lab","key_present":\#(!west)},{"id":"other","key_present":true}]}"#
                return reply(request, payload: payload, command: "providers ls", host: host)
            case "/v1/providers/roster":
                if partial.get() { throw URLError(.timedOut) }
                let roster = """
                {"agents":[{"runtime":"r","account":"r:a","installed":true,"models":[
                {"provider":"lab","id":"m","label":"ignored"},{"provider":"other","id":"m","hidden":true},{"id":"native"}]},
                {"runtime":"s","account":"s:a","installed":false,"models":[{"provider":"other","id":"m"}]}]}
                """
                return reply(request, payload: roster, command: "launch-options", host: host)
            default: throw CheckFailure("Unexpected request")
            }
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "demo")
        await store.refresh()
        await store.refreshReport("all")
        try expectEqual(await transport.requests.count, 4)
        for id in store.reportHosts { await store.refreshReport(id) }
        let reads = await transport.requests.dropFirst(4)
        try expectEqual(reads.count, 8)
        try expectTrue(reads.allSatisfy { $0.httpMethod == "GET" && $0.httpBody == nil })
        let east = try require(store.reports["east"])
        let west = try require(store.reports["west"])
        try expectEqual(east.accounts?.first?.limits.first?.reading(at: now).percent, 70)
        try expectEqual(west.accounts?.first?.limits.first?.reading(at: now).percent, 40)
        try expectEqual(west.spend, "10 retained session tokens (partial)")
        try expectEqual(east.providers?.first?.choices, ["r · r:a · m"])
        try expectTrue(east.providers?.last?.choices.isEmpty == true)
        try expectTrue(east.providers?.last?.status.contains("No supported") == true)
        try expectTrue(west.providers?.first?.status.contains("Missing key") == true)
        partial.set(true)
        await store.refreshReport("east")
        let changed = try require(store.reports["east"])
        try expectEqual(changed.accounts?.first?.status(at: now), "Exhausted")
        try expectEqual(changed.issues.count, 3)
        try expectEqual(changed.spend, "20 retained session tokens (partial)")
        try expectTrue(changed.providers?.first?.status.contains("roster unavailable") == true)
        try expectEqual(store.reports["west"]?.issues, [])
        partial.set(false)
        await store.refreshReport("east")
        try expectEqual(store.reports["east"]?.issues, [])
        groups.set(#"["usage"]"#)
        await store.refresh()
        let before = await transport.requests.count
        await store.refreshReport("west")
        try expectEqual(await transport.requests.dropFirst(before).compactMap { $0.url?.path }, ["/v1/usage/accounts", "/v1/usage"])
        try expectNil(store.reports["west"]?.providers)
        groups.set("[]")
        await store.refresh()
        try expectEqual(store.reportAvailability("west"), .unsupported)
        try expectTrue(store.reports.isEmpty)
        store.disconnect()
    }

    func testReportLifetime() async throws {
        let gate = GatedTransport()
        let holdUsage = LockedBox(false)
        await gate.hold("usage")
        let transport = RecordingTransport { request in
            let host = String(request.url?.query?.dropFirst(5) ?? "")
            switch request.url?.lastPathComponent {
            case "status":
                let rows = ["workshop", "a", "b", "c", "d", "e"].map { #"{"id":"\#($0)","reachable":true}"# }
                return reply(request, payload: "{\"hosts\":[\(rows.joined(separator: ","))]}", groups: #"["usage"]"#)
            case "accounts": return reply(request, payload: #"{"accounts":[]}"#, command: "accounts ls", host: host)
            case "usage" where host == "workshop" && holdUsage.get(): return try await gate.data(for: request)
            case "usage": return reply(request, payload: #"{"scope":"retained_sessions","tokens":42}"#, host: host)
            default: return statusReply(request)
            }
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "demo")
        await store.refreshReport("workshop")
        holdUsage.set(true)
        let slow = Task { await store.refreshReport("workshop") }
        await gate.waitFor("usage")
        try expectEqual(store.reportAvailability("workshop"), .loading)
        try expectFalse(store.canRefreshReport("workshop"))
        try expectEqual(store.reports["workshop"]?.spend, "42 retained session tokens (partial)")
        try expectEqual(store.reports["workshop"]?.issues, [])
        for id in ["a", "b", "c", "d", "e"] { await store.refreshReport(id) }
        try expectEqual(Set(store.reports.keys), ["b", "c", "d", "e"])
        try expectEqual(store.reports["e"]?.spend, "42 retained session tokens (partial)")
        store.disconnect()
        try await gate.release("usage", payload: #"{"scope":"retained_sessions","tokens":99}"#)
        await slow.value
        try expectTrue(store.reports.isEmpty)
    }

    func testDemo() async throws {
        let raw = #"{"providers":[{"id":"lab","headers":"private","key":"private","base_url":"private"}],"accounts":[{"id":"r:a","runtime":"r","home":"private"}]}"#
        let data = try JSONDecoder().decode(ReportData.self, from: Data(raw.utf8))
        try expectFalse(String(decoding: try JSONEncoder().encode(data), as: UTF8.self).contains("private"))
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false)
        await store.startDemo()
        await store.refreshReport("workshop")
        let demo = try require(store.reports["workshop"])
        try expectEqual(demo.accounts?.first?.limits.first?.reading(at: Date()).percent, 86)
        try expectTrue(demo.accounts?.last?.status(at: now).contains("Signed out") == true)
        try expectEqual(demo.providers?.first?.choices, ["stub · stub:team · sample-large"])
        try expectEqual(store.reportAvailability("build-box"), .stale)
        await store.setDemoOffline(true)
        try expectEqual(store.reports["workshop"]?.issues.count, 4)
        store.disconnect()
        try expectTrue(store.reports.isEmpty)
    }
}
