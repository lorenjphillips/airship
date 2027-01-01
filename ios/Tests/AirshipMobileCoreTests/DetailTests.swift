import Foundation
@testable import AirshipMobileCore

@MainActor
final class DetailTests {
    private let target = try! UnitReference(host: "workshop", unit: "planner")

    func testDemo() async throws {
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false)
        await store.startDemo()
        defer { store.disconnect() }
        let detail = SessionDetailState(store: store, target: target)
        detail.open()
        try await eventually { !detail.loading }
        try expectTrue(detail.supportsChat)
        try expectEqual(detail.position, .latest)
        try expectNil(detail.lastReply)
        let initial = try require(detail.timeline)
        let turns = initial.events.map { ChatTurn($0) }
        try expectEqual(turns.map(\.heading), ["You", nil, "Edit garden filter · Completed", "Assistant"])
        try expectEqual(turns.filter(\.collapsible).map(\.id), ["edit"])
        detail.toggle("thought")
        detail.toggle("edit")
        detail.toggle("ask")
        try expectEqual(detail.timeline?.expanded, ["thought", "edit", ToolRun.key("edit")])
        let conversation = try require(store.conversation(for: target))
        store.setDraft("keep this draft", for: .send(conversation))
        detail.visible("thought")
        detail.proximity(atBottom: false)
        try expectEqual(detail.position, .latest)
        await detail.earlier()
        try expectEqual(detail.timeline?.events.first?.id, "start")
        try expectFalse(detail.timeline?.positionRevision == initial.positionRevision)
        try expectEqual(detail.position, .message("thought"))
        try expectEqual(store.draft(for: .send(conversation)), "keep this draft")
        detail.beginScroll()
        detail.visible("plan")
        await detail.endScroll()
        detail.switchMode()
        try await eventually { !detail.loading }
        try expectNil(detail.timeline)
        try expectTrue(store.outputs[target] != nil)
        detail.switchMode()
        try await eventually { !detail.loading }
        try expectEqual(detail.position, .message("plan"))
        try expectEqual(detail.timeline?.expanded, ["thought", "edit", ToolRun.key("edit")])
        detail.close()
        detail.open()
        try await eventually { !detail.loading }
        try expectEqual(detail.position, .message("plan"))
        let revision = detail.timeline?.positionRevision
        try expectTrue(await store.send(to: conversation, text: "first"))
        await detail.refresh()
        detail.proximity(atBottom: true)
        await detail.endScroll()
        try expectEqual(detail.latestLabel, "Latest · 1 new")
        try expectEqual(detail.timeline?.positionRevision, revision)
        try expectEqual(detail.position, .message("plan"))
        try expectEqual(detail.timeline?.events.last?.id, "reply")
        detail.beginScroll()
        detail.proximity(atBottom: true)
        await detail.endScroll()
        try expectEqual(detail.position, .latest)
        try expectNil(detail.latestLabel)
        try expectEqual(detail.timeline?.events.last?.text, "Queued · first")
        try expectEqual(detail.timeline?.events.first?.id, "start")
        try expectFalse(detail.timeline?.positionRevision == revision)
        detail.beginScroll()
        detail.proximity(atBottom: false)
        detail.visible("start")
        await detail.endScroll()
        await detail.latest()
        try expectEqual(detail.position, .latest)
        try expectEqual(detail.timeline?.events.first?.id, "ask")
        try expectEqual(store.draft(for: .send(conversation)), "keep this draft")
        let lane = try require(store.host("workshop")?.units?.first { $0.name == "build-search" }?.reference(on: "workshop"))
        let other = SessionDetailState(store: store, target: lane)
        other.open()
        try await eventually { !other.loading }
        try expectEqual(other.working, "Working · Checking the search changes")
        try expectEqual(other.timeline?.expanded, [])
        try expectNil(detail.timeline)
    }

    func testScroll() async throws {
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false)
        await store.startDemo()
        defer { store.disconnect() }
        let detail = SessionDetailState(store: store, target: target)
        detail.open()
        try await eventually { !detail.loading }
        detail.beginScroll()
        detail.proximity(atBottom: false)
        detail.visible("edit")
        let anchor = try require(detail.timeline?.anchor)
        detail.visible("thought")
        try expectEqual(detail.timeline?.anchor, anchor)
        try expectEqual(detail.position, .message("thought"))
        detail.close()
        detail.open()
        try expectEqual(detail.position, .message("thought"))
        try await eventually { !detail.loading }
        let other = SessionDetailState(store: store, target: target)
        detail.beginScroll()
        detail.visible("edit")
        other.open()
        detail.close()
        try expectEqual(other.position, .message("edit"))
        try await eventually { !other.loading }
        other.beginScroll()
        other.proximity(atBottom: false)
        await store.setDemoOffline(true)
        other.visible("reply")
        other.proximity(atBottom: true)
        await other.endScroll()
        other.close()
        await store.setDemoOffline(false)
        detail.open()
        try expectEqual(detail.position, .message("reply"))
        try await eventually { !detail.loading }
        var event = TranscriptEvent(id: "reply", kind: "assistant", text: "partial")
        try expectEqual(detail.turn(for: event), ChatTurn(event))
        event.text = "partial and more"
        try expectEqual(detail.turn(for: event).copyText, "partial and more")
    }

    func testWholeToolText() async throws {
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false)
        await store.startDemo()
        defer { store.disconnect() }
        let detail = SessionDetailState(store: store, target: target)
        detail.open()
        try await eventually { !detail.loading }
        let session = detail.timeline?.session
        func load(_ events: [TranscriptEvent]) throws {
            try store.transcripts.timeline.apply(.init(host: "workshop", unit: "planner", session_id: session,
                                                       events: events, cursor: "2"), for: .after("1"))
        }
        func shortened(_ event: TranscriptEvent) throws -> [Bool?] {
            let whole = try require(detail.timeline).whole.contains(event.id)
            guard case .tool(let tool) = detail.turn(for: event, whole: whole).kind else { throw CheckFailure("Expected tool") }
            return [tool.output?.isShortened, tool.diff?.isShortened]
        }
        let lines = String(repeating: "🌱 line\n", count: 300)
        var event = TranscriptEvent(id: "full", kind: "tool", truncated: true, tool: TranscriptTool(result: .init(text: lines)))
        let samples = [("output", "near\n" + lines + "far", "near"), ("diff", "near", "+near\n" + lines + "+far")].map {
            TranscriptEvent(id: $0, kind: "tool", text: "note", tool: TranscriptTool(name: "run", result: .init(text: $1, diff: $2)))
        }
        try load(samples + [event])
        for sample in samples {
            var find = MessageFind()
            find.update("near", events: [sample], lines: nil)
            for match in find.matches { detail.revealMatch(match) }
            try expectTrue(try shortened(sample).contains(true))
            find.update("far", events: [sample], lines: nil)
            detail.revealMatch(try require(find.current))
            try expectEqual(try shortened(sample), [false, false])
        }
        try expectEqual(try shortened(event), [true, nil])
        event.truncated = false
        try store.transcripts.timeline.apply(.init(host: "workshop", unit: "planner", session_id: session,
                                                   events: [event]), for: .full("full"))
        try expectEqual(try shortened(event), [false, nil])
    }

    func testFull() async throws {
        let transport = DemoTransport()
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://demo.invalid", token: "demo-only")
        defer { store.disconnect() }
        let detail = SessionDetailState(store: store, target: target)
        detail.open()
        try await eventually { !detail.loading }
        let preview = detail.timeline?.events.last
        await transport.setOffline(true)
        await detail.full("reply")
        try expectTrue(detail.issue != nil)
        try expectEqual(detail.timeline?.failedFull, ["reply"])
        try expectEqual(detail.timeline?.events.last, preview)
        try expectNil(detail.lastReply)
        await transport.setOffline(false)
        await detail.refresh()
        try expectEqual(detail.timeline?.failedFull, ["reply"])
        await detail.full("reply")
        try expectNil(detail.issue)
        try expectEqual(detail.timeline?.failedFull, [])
        let code = "let matches = plants.filter { $0.name.localizedCaseInsensitiveContains(query) }\n"
        let expected = "**Search** now ignores case.\n\n" + "```swift\n" + code + "```\n\nTry searching for _basil_."
        try expectEqual(detail.lastReply, expected)
        let turn = ChatTurn(try require(detail.timeline?.events.last))
        guard case .code(let block) = turn.blocks.dropFirst().first?.content else { try fail("Expected code") }
        try expectEqual(block.copyText, code)
        let conversation = try require(store.conversation(for: target))
        try expectTrue(await store.send(to: conversation, text: "next"))
        await detail.refresh()
        try expectEqual(detail.lastReply, expected)
    }

    func testOwnership() async throws {
        let gate = GatedTransport()
        await gate.hold("transcript")
        let enabled = LockedBox(false)
        let transport = RecordingTransport { request in
            switch request.url?.lastPathComponent {
            case "status":
                return reply(request, payload: #"{"hosts":[{"id":"workshop","reachable":true,"units":[{"name":"planner"}]}]}"#,
                             groups: enabled.get() ? #"["transcript"]"# : "[]")
            case "transcript": return try await gate.data(for: request)
            case "peek": return reply(request, payload: #"{"unit":"planner","lines":["legacy"]}"#)
            default: return statusReply(request)
            }
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://demo.invalid", token: "demo-only")
        defer { store.disconnect() }
        let sessions = SessionDetailState(store: store, target: target)
        let inbox = SessionDetailState(store: store, target: target)
        sessions.open()
        try await eventually { !sessions.loading }
        try expectFalse(sessions.supportsChat)
        try expectNil(sessions.timeline)
        try expectEqual(store.outputs[target]?.lines, ["legacy"])
        enabled.set(true)
        await store.refresh()
        await gate.waitFor("transcript")
        inbox.open()
        sessions.close()
        sessions.switchMode()
        await sessions.latest()
        await sessions.refresh()
        try expectTrue(inbox.loading)
        try expectNil(sessions.timeline)
        try await gate.release("transcript", payload: #"{"host":"workshop","unit":"planner","session_id":"s","events":[{"id":"a","kind":"thinking"}],"cursor":"1"}"#)
        try await eventually { !inbox.loading }
        try expectEqual(inbox.position, .latest)
        try expectEqual(await transport.requests.filter { $0.url?.lastPathComponent == "peek" }.count, 1)
        try expectEqual(await gate.requests.count, 1)
        inbox.toggle("a")
        try expectEqual(inbox.timeline?.expanded, ["a"])
        let events = (0..<ConversationTimeline.limit).map { TranscriptEvent(id: "tool-\($0)", kind: "tool") }
        try store.transcripts.timeline.apply(.init(host: "workshop", unit: "planner", session_id: "s", events: events, cursor: "2"), for: .after("1"))
        try expectEqual(inbox.timeline?.expanded, [])
        inbox.close()
        await store.refresh()
        try expectEqual(await gate.requests.count, 1)
    }
}
