import Foundation
@testable import AirshipMobileCore

private let hosts = """
{"hosts":[{"id":"workshop","label":"Lab","reachable":true,"units":[{"name":"planner","session_id":"s+1","runtime":"stub"}]},
          {"id":"other","label":"Lab","reachable":true,"units":[]}]}
"""

private func hit(_ host: String, _ event: String = "event?") -> String {
    """
    {"host":"\(host)","unit":"planner","runtime":"stub","session_id":"s+1","event_id":"\(event)",
     "snippet":"🌱 basil","ranges":[[2,7]]}
    """
}

private func page(_ rows: [String], before: String? = nil, complete: Bool = true) -> String {
    """
    {"results":[\(rows.joined(separator: ","))],"before":\(before.map { "\"\($0)\"" } ?? "null"),
     "complete":\(complete),"warnings":["Limited coverage"]}
    """
}

@MainActor
final class SearchTests {
    private func connect(_ transport: any HTTPTransport) async -> MobileStore {
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "fixture-secret")
        return store
    }

    func testFind() async throws {
        let transport = RecordingTransport()
        let store = await connect(transport)
        defer { store.disconnect() }
        let target = try UnitReference(host: "workshop", unit: "planner")
        await store.selectUnit(target, owner: UUID())
        var find = MessageFind()
        find.update("OUTPUT", events: nil, lines: store.outputs[target]?.lines)
        try expectEqual(find.current?.id, "0")
        store.editSearch("hidden")
        store.searchMessages()
        try expectFalse(store.searching)
        try expectFalse(await transport.requests.contains { $0.url?.path == "/v1/search" })
        let events = [TranscriptEvent(id: "a", text: "A.+ a.+"),
                      TranscriptEvent(id: "b", tool: TranscriptTool(result: .init(diff: "+a.+")))]
        find.update("a.+", events: events, lines: nil)
        try expectEqual(find.matches.map(\.id), ["a", "a", "b"])
        find.step(backward: true)
        try expectEqual(find.index, 2)
        find.update("a.+", events: events + [.init(id: "new", text: "a.+")], lines: nil)
        try expectEqual(find.matches.map(\.id), ["a", "a", "b", "new"])
        try expectEqual(find.index, 2)
        find.update("a.+", events: [.init(id: "earlier", text: "a.+")] + events, lines: nil)
        try expectEqual(find.index, 3)
        find.step(backward: false)
        try expectEqual(find.index, 0)
        find.update("x", events: nil, lines: [String(repeating: "x", count: 1200)])
        try expectEqual(find.matches.count, 1000)
        let padding = String(repeating: " ", count: 27)
        let line = "🌱" + padding + "needle" + padding + "e\u{301}"
        find.update("needle", events: nil, lines: [line])
        let match = try require(find.current)
        try expectEqual(String(match.excerpt.characters), line)
        find.update("absent", events: events, lines: nil)
        find.step(backward: true)
        try expectNil(find.current)
    }

    func testPages() async throws {
        let query = " --host all e\u{301}🌱\n?&+ "
        let transport = RecordingTransport { request in
            switch request.url?.lastPathComponent {
            case "status": return reply(request, payload: hosts, groups: #"["search"]"#)
            case "search":
                let body = try JSONDecoder().decode([String:String].self, from: require(request.httpBody))
                switch body["before"] {
                case nil: return reply(request, payload: page([], before: "opaque?+/=", complete: false))
                case "opaque?+/=":
                    return reply(request, payload: page([hit("workshop"), hit("other")], before: "next", complete: false),
                                 ok: false, error: #"{"kind":"partial","details":{"hosts":{"lost":{"message":"Offline"}}}}"#)
                case "next": return reply(request, payload: page([hit("other"), hit("other", "later")], before: "expired"))
                default: return reply(request, payload: "null", ok: false, error: #"{"kind":"usage","code":"invalid_value"}"#)
                }
            default: return statusReply(request)
            }
        }
        let store = await connect(transport)
        defer { store.disconnect() }
        store.editSearch(query)
        store.searchMessages()
        try await eventually { !store.searching }
        try expectTrue(store.search.indexing && store.search.hasMore)
        store.searchMessages(more: true)
        try await eventually { !store.searching }
        try expectEqual(store.search.results.map(\.host), ["workshop", "other"])
        try expectTrue(store.search.warnings.contains("lost · Offline"))
        try expectTrue(store.search.warnings.contains("Limited coverage"))
        let first = try require(store.search.results.first)
        let preview = first.preview
        let emphasized = try require(preview.runs.first { $0.inlinePresentationIntent == .stronglyEmphasized })
        try expectEqual(String(preview.characters[emphasized.range]), "basil")
        store.openHit(first)
        try expectNil(store.search.context)
        for _ in 0..<2 {
            store.searchMessages(more: true)
            try await eventually { !store.searching }
        }
        try expectEqual(store.search.results.count, 3)
        try expectFalse(store.search.hasMore)
        try expectTrue(store.search.error != nil)
        let requests = await transport.requests.filter { $0.url?.path == "/v1/search" }
        try expectEqual(requests.count, 4)
        for request in requests {
            try expectEqual(request.httpMethod, "POST")
            try expectNil(request.url?.query)
            let body = try JSONDecoder().decode([String:String].self, from: require(request.httpBody))
            try expectEqual(Array(try require(body["query"]).utf8), Array(query.utf8))
        }
        _ = try CompanionRequest<SearchPage>.search(String(repeating: "🌱", count: 256), before: nil)
        try expectThrows(try CompanionRequest<SearchPage>.search(String(repeating: "🌱", count: 257), before: nil))
        try expectThrows(try CompanionRequest<SearchPage>.search("x", before: "é"))
        try expectThrows(try CompanionRequest<SearchPage>.search("x", before: String(repeating: "x", count: 24577)))
    }

    func testLimit() async throws {
        let transport = RecordingTransport { request in
            switch request.url?.lastPathComponent {
            case "status": return reply(request, payload: hosts, groups: #"["search"]"#)
            case "search":
                let body = try JSONDecoder().decode([String:String].self, from: require(request.httpBody))
                let start = Int(body["before"] ?? "0") ?? 0
                let rows = (start..<(start + 29)).map { hit("workshop", String($0)) }
                return reply(request, payload: page(rows, before: String(start + 29), complete: false))
            default: return statusReply(request)
            }
        }
        let store = await connect(transport)
        defer { store.disconnect() }
        store.editSearch("basil")
        for index in 0..<11 {
            store.searchMessages(more: index > 0)
            try await eventually { !store.searching }
        }
        try expectEqual(store.search.results.map(\.event_id), (0..<300).map { String($0) })
        try expectFalse(store.search.hasMore || store.search.indexing)
    }

    func testCancellation() async throws {
        let gate = GatedTransport()
        await gate.hold("search")
        let delay = LockedBox(true)
        let transport = RecordingTransport { request in
            switch request.url?.lastPathComponent {
            case "status": return reply(request, payload: hosts, groups: #"["search","transcript"]"#)
            case "search":
                let body = try JSONDecoder().decode([String:String].self, from: require(request.httpBody))
                if body["query"]?.utf8.first == 101 { return try await gate.data(for: request) }
                return reply(request, payload: page([hit("other")]))
            case "transcript":
                if delay.get() { return try await gate.data(for: request) }
                return reply(request, payload: #"{"host":"other","unit":"planner","session_id":"s+1","events":[{"id":"wrong"}]}"#)
            default: return statusReply(request)
            }
        }
        let store = await connect(transport)
        defer { store.disconnect() }
        store.editSearch("e\u{301}")
        store.searchMessages()
        await gate.waitFor("search")
        store.editSearch("é")
        try expectFalse(store.searching)
        store.searchMessages()
        try await eventually { !store.searching }
        try await gate.release("search", payload: page([hit("workshop")]))
        let selected = try require(store.search.results.first)
        await gate.hold("transcript")
        store.openHit(selected)
        await gate.waitFor("transcript")
        store.backToResults()
        delay.set(false)
        store.openHit(selected)
        try await eventually { !store.searching }
        try await gate.release("transcript", payload: #"{"host":"other","unit":"planner","session_id":"s+1","events":[{"id":"event?"}]}"#)
        await Task.yield()
        try expectEqual(store.search.results.map(\.host), ["other"])
        try expectEqual(store.search.context?.events, [])
        try expectTrue(store.search.context?.error != nil)
        let context = try require(await transport.requests.last?.url)
        try expectEqual(context.query, "target=other%3Aplanner&session=s%2B1&around=event%3F&tail=40")
        store.setForeground(false)
        try expectNil(store.search.context)
        try expectEqual(store.search.query, "")
    }

    func testContext() async throws {
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false)
        await store.startDemo()
        defer { store.disconnect() }
        let target = try UnitReference(host: "workshop", unit: "planner")
        let detail = SessionDetailState(store: store, target: target)
        detail.open()
        try await eventually { !detail.loading }
        let thought = try require(detail.timeline?.events.first { $0.id == "thought" })
        var find = MessageFind()
        find.update(try require(thought.text), events: [thought], lines: nil)
        detail.revealMatch(try require(find.current))
        try expectEqual(detail.revealed, "thought")
        try expectEqual(store.timeline.expanded, [])
        let conversation = try require(store.conversation(for: target))
        store.setDraft("keep this", for: .send(conversation))
        store.editSearch("BASIL")
        store.searchMessages()
        try await eventually { !store.searching }
        let archive = try require(store.search.results.last)
        let other = try require(store.host("workshop")?.units?.first { $0.name == "review-ui" }?.reference(on: "workshop"))
        let unrelated = try require(store.conversation(for: other))
        let mode = store.composerMode(for: unrelated)
        store.openHit(archive)
        try expectEqual(store.composerMode(for: unrelated), mode)
        try expectFalse(store.canSubmit(conversation))
        try expectFalse(await store.send(to: conversation, text: "blocked"))
        try await eventually { !store.searching }
        try expectEqual(store.search.context?.events.first?.id, "layout")
        try expectFalse(store.canReturnToLatest)
        try expectFalse(store.canDiscard(conversation))
        store.openHit(archive, latest: true)
        try await eventually { !store.searching }
        try expectEqual(store.search.context?.events.last?.id, "layout")
        store.returnToLatest()
        try expectEqual(store.timeline.anchor, "thought")
        store.backToResults()
        let live = try require(store.search.results.first)
        store.openHit(live)
        try await eventually { !store.searching }
        try expectEqual(store.search.context?.anchor, "plan")
        try expectEqual(store.search.context?.events.first?.id, "plan")
        try expectFalse(store.canSend(target))
        try expectTrue(store.canReturnToLatest)
        let revision = store.timeline.positionRevision
        store.returnToLatest()
        try expectNil(store.search.context)
        try await eventually { !store.loadingTimeline }
        try expectTrue(store.timeline.positionRevision != revision)
        try expectNil(store.timeline.anchor)
        try expectEqual(store.timeline.session, "garden")
        try expectTrue(store.canSubmit(conversation))
        try expectEqual(store.draft(for: .send(conversation)), "keep this")
    }
}
