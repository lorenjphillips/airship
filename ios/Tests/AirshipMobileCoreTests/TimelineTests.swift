import Foundation
@testable import AirshipMobileCore

private func snapshot(_ revision: Int = 1) -> String {
    """
    {"hosts":[{"id":"workshop","reachable":true,"units":[
      {"name":"planner","unit_id":"u-01","session_id":"s+1","launch_id":"launch","conversation_revision":\(revision)},
      {"name":"other"}]}]}
    """
}

private func history(_ events: String, revision: Int = 1, fields: String = "") -> String {
    """
    {"host":"workshop","unit":"planner","unit_id":"u-01","session_id":"s+1","launch_id":"launch",
     "conversation_revision":\(revision),"events":[\(events)]\(fields)}
    """
}

private let tail = history(#"{"id":"a","kind":"assistant","text":"hi","truncated":true},{"id":"b"}"#,
                           fields: #","before":"prev?","cursor":"now+/=&""#)

@MainActor
final class TimelineTests {
    private let target = try! UnitReference(host: "workshop", unit: "planner", unitID: "u-01")

    private func connect(_ transport: any HTTPTransport) async -> MobileStore {
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "fixture-secret")
        return store
    }

    private func page(_ events: [TranscriptEvent], cursor: String = "next") -> TranscriptPage {
        TranscriptPage(host: "workshop", unit: "planner", session_id: "s+1", events: events, cursor: cursor)
    }

    func testMerge() throws {
        var timeline = ConversationTimeline()
        let tool = #"""
        {"id":"tool","kind":"tool","ts":7,"tool":{"name":"Read","call_id":"call","input":{"args":[true,3,"λ",null]},
          "category":"read","title":"Read","status":"error","result":{"text":"failed","exit":1,"diff":"-a\n+b"}}}
        """#
        let update = try JSONDecoder().decode(TranscriptPage.self, from: Data(history(tool, fields: #","cursor":"two""#).utf8))
        let result = try require(update.events.first?.tool)
        try expectEqual(result.result?.exit, 1)
        try expectEqual(result.result?.diff, "-a\n+b")
        try expectEqual(result.input, .object(["args": .array([.bool(true), .number(3), .string("λ"), .null])]))
        try timeline.apply(page([.init(id: "tool"), .init(id: "b")]), for: .tail)
        try timeline.apply(update, for: .after("next"))
        try expectEqual(timeline.events.map(\.id), ["tool", "b"])
        try expectEqual(timeline.events.first?.tool, result)
        try timeline.apply(page([.init(id: "b", text: "edit"), .init(id: "c"), .init(id: "c", text: "last")]), for: .after("two"))
        try expectEqual(timeline.events.map(\.id), ["tool", "b", "c"])
        try expectEqual(timeline.events.last?.text, "last")
        timeline.browse(at: "b")
        try timeline.apply(page([.init(id: "a"), update.events[0]], cursor: "indexed"), for: .before("old"))
        try expectEqual(timeline.events.map(\.id), ["a", "tool", "b", "c"])
        try expectEqual(timeline.anchor, "b")
        try expectEqual(timeline.cursor, "next")
        try timeline.apply(page([.init(id: "b", text: "updated"), .init(id: "pending"), .init(id: "pending")],
                                cursor: "polled"), for: .after("next"))
        try expectEqual(timeline.events.map(\.id), ["a", "tool", "b", "c"])
        try expectEqual(timeline.events[2].text, "updated")
        try expectEqual(timeline.anchor, "b")
        try expectEqual(timeline.pendingCount, 1)
        var reset = page([.init(id: "b", text: "reset update"), .init(id: "new")])
        reset.reset = true
        try timeline.apply(reset, for: .after("polled"))
        try expectEqual(timeline.events.count, 4)
        try expectEqual(timeline.events[2].text, "reset update")
        try expectEqual(timeline.pendingCount, 1)
        try expectTrue(timeline.needsLatest)
        try expectEqual(timeline.resumeLive(), .tail)
        try expectEqual(timeline.refresh, .tail)
        try expectEqual(timeline.events.map(\.id), ["a", "tool", "b", "c"])
        try timeline.apply(update, for: .tail)
        try timeline.apply(reset, for: .after("two"))
        try expectEqual(timeline.events.map(\.id), ["b", "new"])
        try expectFalse(timeline.browsing)
        try expectFalse(timeline.canLoadEarlier)
    }

    func testBounds() throws {
        var timeline = ConversationTimeline()
        for first in stride(from: 0, to: 5000, by: 40) {
            let events = (first..<(first + 40)).map { TranscriptEvent(id: String($0)) }
            try timeline.apply(page(events), for: first == 0 ? .tail : .after("next"))
            try expectTrue(timeline.events.count <= ConversationTimeline.limit)
        }
        try expectEqual(timeline.events.first?.id, "4600")
        try expectEqual(timeline.events.last?.id, "4999")
        try expectEqual(timeline.earlier, .around("4600"))
        try expectNil(timeline.recover(from: .around("4600"), issue: MobileError(.offline, "Offline")))
        try expectEqual(timeline.earlier, .around("4600"))
        timeline.browse(at: "4601")
        try timeline.apply(page([.init(id: "4599"), .init(id: "4600"), .init(id: "4601")]), for: .around("4600"))
        try expectEqual(timeline.events.first?.id, "4599")
        try expectEqual(timeline.anchor, "4601")
        try expectTrue(timeline.needsLatest)
        let browsing = timeline.events
        for first in stride(from: 5000, to: 10000, by: 40) {
            let events = (first..<(first + 40)).map { TranscriptEvent(id: String($0)) }
            try timeline.apply(page(events), for: .after("next"))
        }
        try expectEqual(timeline.pendingCount, ConversationTimeline.limit)
        try expectEqual(timeline.events, browsing)
        try expectNil(timeline.recover(from: .after("expired"), issue: MobileError(.server, "Expired", code: "cursor_expired")))
        try expectNil(timeline.refresh)
        try expectEqual(timeline.anchor, "4601")
        let large = String(repeating: "λ", count: 256 * 1024)
        let tool = TranscriptTool(input: .object(["data": .string(large)]), result: .init(text: large, diff: large))
        try timeline.apply(page((0..<5).map { .init(id: String($0), tool: tool) }), for: .tail)
        try expectEqual(timeline.events.map(\.id), ["3", "4"])
        try expectEqual(timeline.pendingCount, 0)
        try expectTrue(timeline.eventBytes <= ConversationTimeline.byteLimit)
        let oversized = TranscriptEvent(id: "5", text: String(repeating: "x", count: ConversationTimeline.byteLimit))
        try expectThrows(try timeline.apply(page([oversized]), for: .tail))
        try expectEqual(timeline.events.map(\.id), ["3", "4"])
        var cache = TimelineCache()
        let keys = try (0..<6).map { TranscriptBinding(try UnitReference(host: "workshop", unit: "unit-\($0)"), UnitStatus()) }
        for key in keys { cache.save(timeline, for: key) }
        try expectTrue(cache.bytes <= 8 * 1024 * 1024)
        try expectEqual(cache.count, 2)
        try expectTrue(cache.take(keys[3]).events.isEmpty)
        try expectEqual(cache.take(keys[5]).events, timeline.events)
        try timeline.apply(page([.init(id: "small")]), for: .tail)
        for key in keys { cache.save(timeline, for: key) }
        try expectEqual(cache.count, 4)
        try expectTrue(cache.take(keys[1]).events.isEmpty)
    }

    func testPaging() async throws {
        let latest = LockedBox(tail)
        let transport = RecordingTransport { request in
            switch request.url?.lastPathComponent {
            case "status": return reply(request, payload: snapshot(), groups: #"["transcript"]"#)
            case "transcript":
                let query = request.url?.query ?? ""
                if query.contains("full=a") {
                    return reply(request, payload: history(#"{"id":"a","text":"hi λ","truncated":false}"#))
                }
                if query.contains("before=") {
                    return reply(request, payload: history(#"{"id":"old"},{"id":"a","truncated":true}"#, fields: #","cursor":"indexed""#))
                }
                if query.contains("after=new") {
                    return reply(request, payload: history("", fields: #","cursor":"new""#))
                }
                if query.contains("after=") {
                    return reply(request, payload: history(#"{"id":"a","text":"changed"},{"id":"c"}"#, fields: #","cursor":"new""#))
                }
                return reply(request, payload: latest.get())
            default: return statusReply(request)
            }
        }
        let store = await connect(transport)
        defer { store.disconnect() }
        let owner = UUID()
        await store.selectUnit(target, owner: owner, timeline: true)
        try expectTrue(store.timeline.events.first?.truncated == true)
        await store.loadFullMessage("a")
        await store.loadEarlier(anchor: "b")
        try expectEqual(store.timeline.anchor, "b")
        try expectEqual(store.timeline.events.map(\.id), ["old", "a", "b"])
        try expectEqual(store.timeline.events[1].text, "hi λ")
        await store.refresh()
        try await eventually { !store.loadingTimeline }
        try expectEqual(store.timeline.pendingCount, 1)
        try expectEqual(store.timeline.events[1].text, "changed")
        try expectEqual(store.timeline.events.last?.id, "b")
        store.unselectUnit(target, owner: owner)
        await store.refresh()
        let queries = await transport.requests.filter { $0.url?.lastPathComponent == "transcript" }.map { $0.url?.query }
        let base = "target=workshop%3Au-01"
        try expectEqual(queries, ["\(base)&tail=40", "\(base)&session=s%2B1&full=a",
                                  "\(base)&session=s%2B1&before=prev%3F&tail=40",
                                  "\(base)&session=s%2B1&after=now%2B%2F%3D%26&tail=40"])
        await store.selectUnit(target, owner: owner, timeline: true)
        try expectEqual(store.timeline.pendingCount, 1)
        try expectEqual(store.timeline.anchor, "b")
        try expectEqual(store.timeline.cursor, "new")
        await store.resumeLive()
        try expectEqual(store.timeline.events.map(\.id), ["old", "a", "b", "c"])
        try expectFalse(store.timeline.browsing)
        try expectEqual(store.timeline.pendingCount, 0)
        let resumedQuery = await transport.requests.last?.url?.query
        try expectEqual(resumedQuery, "\(base)&session=s%2B1&after=now%2B%2F%3D%26&tail=40")
        latest.set(history(#"{"id":"c","text":"latest"}"#, fields: #","cursor":"final""#))
        await store.jumpToLatest()
        try expectEqual(store.timeline.events.map(\.id), ["c"])
        try expectFalse(store.timeline.browsing)
        try expectEqual(store.timeline.pendingCount, 0)
        try expectEqual(store.timeline.refresh, .after("final"))
    }

    func testReplacedFullRead() async throws {
        let gate = GatedTransport()
        await gate.hold("transcript")
        let transport = RecordingTransport { request in
            switch request.url?.lastPathComponent {
            case "status": return reply(request, payload: snapshot(), groups: #"["transcript"]"#)
            case "transcript":
                let query = request.url?.query ?? ""
                if query.contains("full=a") { return try await gate.data(for: request) }
                if query.contains("full=b") {
                    return reply(request, payload: history(#"{"id":"b","text":"whole","truncated":false}"#))
                }
                return reply(request, payload: history(#"{"id":"a","truncated":true},{"id":"b","truncated":true}"#,
                                                       fields: #","cursor":"now""#))
            default: return statusReply(request)
            }
        }
        let store = await connect(transport)
        defer { store.disconnect() }
        await store.selectUnit(target, owner: UUID(), timeline: true)
        let first = Task { await store.loadFullMessage("a") }
        await gate.waitFor("transcript")
        await store.loadFullMessage("b")
        await first.value
        try expectEqual(store.timeline.events.last?.text, "whole")
        try expectEqual(store.timeline.failedFull, [])
        try expectNil(store.timelineError)
        try await gate.release("transcript", payload: history(#"{"id":"a","truncated":true}"#))
    }

    func testInterruptedFullRead() async throws {
        let gate = GatedTransport()
        let reachable = LockedBox(true), missing = LockedBox(true)
        let transport = RecordingTransport { request in
            switch request.url?.lastPathComponent {
            case "status":
                let hosts = reachable.get() ? snapshot() : #"{"hosts":[{"id":"workshop","reachable":false}]}"#
                return reply(request, payload: hosts, groups: #"["transcript"]"#)
            case "transcript":
                guard request.url?.query?.contains("full=a") == true else {
                    return reply(request, payload: history(#"{"id":"a","truncated":true}"#, fields: #","cursor":"now""#))
                }
                if missing.get() { return reply(request, payload: history("", fields: #","reason":"transcript_missing""#)) }
                return try await gate.data(for: request)
            default: return statusReply(request)
            }
        }
        let store = await connect(transport)
        defer { store.disconnect() }
        await store.selectUnit(target, owner: UUID(), timeline: true)
        await store.loadFullMessage("a")
        try expectEqual(store.timeline.reason, "transcript_missing")
        try expectEqual(store.timeline.failedFull, ["a"])
        await store.jumpToLatest()
        try expectEqual(store.timeline.failedFull, [])
        missing.set(false)
        await gate.hold("transcript")
        let read = Task { await store.loadFullMessage("a") }
        await gate.waitFor("transcript")
        reachable.set(false)
        await store.refresh()
        await read.value
        try expectEqual(store.timeline.failedFull, ["a"])
        try await gate.release("transcript", payload: history(#"{"id":"a","truncated":true}"#))
    }

    func testRecovery() async throws {
        let canRecover = LockedBox(true)
        let transport = RecordingTransport { request in
            switch request.url?.lastPathComponent {
            case "status": return reply(request, payload: snapshot(), groups: #"["transcript"]"#)
            case "transcript":
                let query = request.url?.query ?? ""
                if query.contains("around=a"), canRecover.get() {
                    let indexed = #"{"host":"workshop","unit":"planner","session_id":"s+1","events":[{"id":"old"},{"id":"a"}],"before":"expired","cursor":"index"}"#
                    return reply(request, payload: indexed)
                }
                if query.contains("session=") {
                    return reply(request, ok: false, error: #"{"kind":"usage","code":"invalid_value","message":"stale"}"#)
                }
                return reply(request, payload: tail)
            default: return statusReply(request)
            }
        }
        let store = await connect(transport)
        defer { store.disconnect() }
        await store.selectUnit(target, owner: UUID(), timeline: true)
        await store.loadFullMessage("a")
        try expectEqual(store.timelineError?.code, "invalid_value")
        try expectEqual(store.timeline.events.first?.truncated, true)
        await store.refresh()
        try await eventually { !store.loadingTimeline }
        try expectEqual(store.timeline.events.map(\.id), ["a", "b"])
        try expectNil(store.timelineError)
        try expectEqual(await transport.requests.filter { $0.url?.lastPathComponent == "transcript" }.count, 4)
        await store.loadEarlier(anchor: "b")
        try expectEqual(store.timeline.events.map(\.id), ["old", "a", "b"])
        try expectEqual(store.timeline.cursor, "now+/=&")
        try expectEqual(store.timeline.anchor, "b")
        canRecover.set(false)
        await store.loadEarlier(anchor: "old")
        try expectEqual(store.timeline.events.map(\.id), ["old", "a", "b"])
        try expectEqual(store.timeline.anchor, "old")
        try expectFalse(store.timeline.canLoadEarlier)
        try expectEqual(store.timelineError?.code, "invalid_value")
        try expectEqual(await transport.requests.filter { $0.url?.lastPathComponent == "transcript" }.count, 8)
        try expectThrows(try CompanionRequest.transcript(target, .after("bad\n"), session: nil))
        try expectThrows(try CompanionRequest.transcript(target, .before(String(repeating: "x", count: 1025)), session: nil))
        try expectThrows(try CompanionRequest.transcript(target, .full("a"), session: "../other"))
    }

    func testUnavailable() async throws {
        let groups = LockedBox("[]")
        let payload = LockedBox(history("", fields: #","reason":"transcript_missing""#))
        let transport = RecordingTransport { request in
            switch request.url?.lastPathComponent {
            case "status": return reply(request, payload: snapshot(), groups: groups.get())
            case "peek": return reply(request, payload: #"{"unit":"u-01","lines":["Fallback"]}"#)
            case "transcript":
                if !payload.get().contains("transcript_missing") { return reply(request, payload: payload.get()) }
                return reply(request, payload: payload.get(), ok: false,
                             error: #"{"kind":"partial","message":"Incomplete fixture-secret"}"#)
            default: return statusReply(request)
            }
        }
        let store = await connect(transport)
        defer { store.disconnect() }
        await store.selectUnit(target, owner: UUID(), timeline: true)
        try expectNil(store.timelineTarget)
        try expectEqual(store.outputs[target]?.lines, ["Fallback"])
        try expectFalse(await transport.requests.contains { $0.url?.lastPathComponent == "transcript" })
        groups.set(#"["transcript"]"#)
        await store.refresh()
        try await eventually { store.timeline.reason == "transcript_missing" }
        try expectEqual(store.timelineError?.message, "Incomplete <redacted>")
        payload.set(tail)
        await store.jumpToLatest()
        try expectNil(store.timeline.reason)
        for wrong in [history(#"{"id":"x","conversation_revision":2}"#), history("", revision: 2),
                      tail.replacingOccurrences(of: "workshop", with: "box-b"),
                      tail.replacingOccurrences(of: "u-01", with: "u-02"),
                      tail.replacingOccurrences(of: "s+1", with: "other"),
                      history(#"{"id":"bad"},{}"#)] {
            payload.set(wrong)
            await store.jumpToLatest()
            try expectEqual(store.timelineError?.kind, .invalidResponse)
            try expectEqual(store.timeline.events.map(\.id), ["a", "b"])
        }
    }

    func testFences() async throws {
        for change in ["switch", "hide", "pause", "disconnect", "revision", "unsupported"] {
            let gate = GatedTransport()
            let revision = LockedBox(1), supported = LockedBox(true), cancelled = LockedBox(false)
            await gate.hold("transcript")
            let transport = RecordingTransport { request in
                switch request.url?.lastPathComponent {
                case "status":
                    return reply(request, payload: snapshot(revision.get()), groups: supported.get() ? #"["transcript"]"# : "[]")
                case "transcript":
                    if request.url?.query?.contains("other") == true {
                        return reply(request, payload: #"{"unit":"other","host":"workshop","session_id":"s2","events":[{"id":"other"}]}"#)
                    }
                    if revision.get() == 2 { return reply(request, payload: history(#"{"id":"fresh"}"#, revision: 2)) }
                    let result = try await gate.data(for: request)
                    cancelled.set(Task.isCancelled)
                    return result
                default: return statusReply(request)
                }
            }
            let store = await connect(transport)
            let owner = UUID()
            let first = Task { await store.selectUnit(target, owner: owner, timeline: true) }
            await gate.waitFor("transcript")
            try expectTrue(store.loadingTimeline)
            try expectTrue(store.loadingOutputs.isEmpty)
            await store.refresh()
            try expectEqual(await gate.requests.count, 1)
            var expected: [String] = []
            switch change {
            case "switch":
                let other = try UnitReference(host: "workshop", unit: "other")
                await store.selectUnit(other, owner: UUID(), timeline: true)
                store.unselectUnit(target, owner: owner)
                expected = ["other"]
            case "hide": store.unselectUnit(target, owner: owner)
            case "pause": store.setForeground(false)
            case "disconnect": store.disconnect()
            case "revision":
                revision.set(2)
                await store.refresh()
                try await eventually { !store.loadingTimeline }
                expected = ["fresh"]
            default:
                supported.set(false)
                await store.refresh()
            }
            try expectFalse(store.loadingTimeline)
            await first.value
            try await gate.release("transcript", payload: tail)
            try await eventually { cancelled.get() }
            try expectEqual(store.timeline.events.map(\.id), expected)
            try expectNil(store.timelineError)
            store.disconnect()
            try expectTrue(store.timeline.events.isEmpty)
        }
    }
}
