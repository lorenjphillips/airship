import Foundation
@testable import AirshipMobileCore

@MainActor
final class InspectionTests {
    private func values(_ sheet: Inspection, _ name: String) -> [String] {
        sheet.sections.flatMap(\.fields).filter { $0.label == name }.map(\.value)
    }

    func testDemo() async throws {
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false)
        await store.startDemo()
        let host = Inspection(store: store, host: "workshop")
        try expectEqual(values(host, "Slots used"), ["3 of 6"])
        try expectEqual(values(host, "Heavy slots used"), ["Unavailable"])
        try expectEqual(host.sections.last?.fields.first?.session?.unit, "review-ui")
        await host.retry()
        try expectNil(host.failure)
        let stale = Inspection(store: store, host: "build-box")
        try expectEqual(stale.health, "Last known · Unreachable")
        await stale.retry()
        try expectNil(stale.failure)
        try expectEqual(stale.health, "Last known · Unreachable")
        let target = try require(store.directory.session(named: "build-docs", on: "build-box"))
        let source = try require(store.conversation(for: target))
        let sheet = Inspection(store: store, host: target.host, session: source)
        try expectEqual(values(sheet, "Exit"), ["0"])
        try expectEqual(values(sheet, "Elapsed"), ["12 s"])
        try expectEqual(values(sheet, "From"), ["workshop"])
        try expectEqual(values(sheet, "Destination"), ["build-box"])
        try expectEqual(values(sheet, "Chip"), ["Preview ready"])
        try expectEqual(values(sheet, "Commit"), ["abc1234"])
        try expectFalse(sheet.readsLane)
        await store.setDemoOffline(true)
        try expectFalse(host.canRetry)
        try expectEqual(host.health, "Last known · Offline")
        store.disconnect()
        try expectTrue(sheet.sections.isEmpty)
    }

    func testHost() async throws {
        let mode = LockedBox(0)
        let transport = RecordingTransport { request in
            switch request.url?.lastPathComponent {
            case "status":
                let row = mode.get() == 0 ? """
                "permissions":{"mode":"ask","policy_stale":true},"events":[{"title":"Saved"}],
                "units":[{"name":"runner","dir":"/demo/Folder","activity":"moving","permissions":{"exceeds_host":true},
                "move":{"role":"source","to":"studio","state":"frozen","phase":"transfer"}}]
                """ : #""error":{"message":"private","code":"version_skew","hint":"private"}"#
                return reply(request, payload: #"{"hosts":[{"id":"workshop","reachable":true,\#(row)}]}"#,
                             groups: mode.get() == 0 ? "[]" : #"["inspect"]"#)
            case "host-status":
                if mode.get() == 3 {
                    return reply(request, payload: #"{"hosts":[{"id":"workshop","reachable":true,"error":{"code":"busy","message":"private"}}]}"#, command: "status")
                }
                let id = mode.get() == 1 ? "studio" : "workshop"
                return reply(request, payload: #"{"hosts":[{"id":"\#(id)","label":"Recovered","reachable":true}]}"#, command: "status")
            default: return statusReply(request)
            }
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://demo.invalid", token: "demo-only")
        let host = Inspection(store: store, host: "workshop")
        try expectFalse(host.canRetry)
        let target = try UnitReference(host: "workshop", unit: "runner")
        let sheet = Inspection(store: store, host: target.host, session: try require(store.conversation(for: target)))
        try expectEqual(values(sheet, "Phase"), ["transfer"])
        try expectEqual(values(sheet, "Destination"), ["studio"])
        try expectEqual(values(sheet, "Policy"), ["Exceeds host permissions"])
        try expectTrue(sheet.sections.flatMap(\.fields).contains { $0.copy && $0.value == "/demo/Folder" })
        mode.set(1)
        await store.refresh()
        try expectEqual(host.health, "Last known · Reachable with error")
        try expectEqual(values(host, "Policy"), ["Stale · Review on Mac"])
        try expectEqual(values(host, "Event"), ["Saved"])
        try expectTrue(host.diagnostic.contains("version_skew"))
        try expectFalse(host.diagnostic.contains("private"))
        await host.retry()
        try expectEqual(host.failure, "Host refresh failed")
        mode.set(3)
        await host.retry()
        try expectNil(host.failure)
        try expectEqual(host.health, "Last known · Reachable with error")
        try expectTrue(host.diagnostic.contains("busy"))
        try expectEqual(store.host("workshop")?.error?.code, "version_skew")
        mode.set(2)
        await host.retry()
        try expectEqual(host.title, "Recovered")
        try expectFalse(store.host("workshop")?.acceptsWrites == true)
        try expectEqual(await transport.requests.suffix(2).map { $0.url?.query }, ["host=workshop","host=workshop"])
    }

    func testLane() async throws {
        let launch = String(repeating: "a", count: 32)
        let returned = LockedBox("wrong")
        let transport = RecordingTransport { request in
            switch request.url?.lastPathComponent {
            case "status":
                return reply(request, payload: """
                {"hosts":[{"id":"workshop","reachable":true,"units":[{"name":"task","unit_id":"u-\(launch)",
                "launch_id":"\(launch)","role":"lane","process_kind":"command","activity":"failed","exit":7}]}]}
                """, groups: #"["inspect","transcript"]"#)
            case "lane-result":
                return reply(request, payload: """
                {"unit_id":"u-\(launch)","launch_id":"\(returned.get())","spec":{"argv":["private"]},
                "result":{"status":"failed","summary":"\(String(repeating: "Output ", count: 20000))","data":{"log":"/private/log"},
                "assumed":["Bearer private","task-runner risk-free tokenizer","sk-private","ghp_private","access_token: private"],"blocked":["Wait","demo-only"],"denied":["Policy"],
                "commits":["abc1234","private"],"links":["https://example.test/org/tokenizer/pull/4","https://example.test/1","file:///private","https://example.test/1",
                "https://bad-.example.test","https://..example.test","https://private@example.test","https://example.test/?key=private","https://","http://example.test"]}}
                """, command: "show")
            default: return statusReply(request)
            }
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://demo.invalid", token: "demo-only")
        let target = try require(store.directory.session(named: "task", on: "workshop"))
        await store.selectUnit(target, owner: UUID())
        await store.loadOutput(target)
        let sheet = Inspection(store: store, host: target.host, session: try require(store.conversation(for: target)))
        await sheet.retry()
        try expectEqual(sheet.failure, "Lane result unavailable")
        try expectEqual(values(sheet, "Exit"), ["7"])
        returned.set(launch)
        await sheet.retry()
        try expectNil(sheet.failure)
        try expectEqual(values(sheet, "Summary").first?.utf8.count, 1024)
        try expectEqual(values(sheet, "Blocked"), ["Wait", "Review on Mac"])
        try expectEqual(values(sheet, "Denied"), ["Policy"])
        try expectEqual(values(sheet, "Assumed"), ["Review on Mac", "task-runner risk-free tokenizer", "Review on Mac", "Review on Mac", "Review on Mac"])
        try expectEqual(sheet.sections.flatMap(\.fields).compactMap(\.url).map(\.absoluteString), ["https://example.test/org/tokenizer/pull/4", "https://example.test/1"])
        try expectFalse(sheet.sections.flatMap(\.fields).contains { $0.value.contains("private") })
        let calls = await transport.requests
        try expectEqual(calls.count, 4)
        try expectEqual(calls.last?.url?.absoluteString, "https://demo.invalid/v1/lane-result?target=workshop%3Au-\(launch)")
    }
}
