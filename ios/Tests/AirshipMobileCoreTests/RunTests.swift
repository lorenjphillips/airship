import Foundation
@testable import AirshipMobileCore

@MainActor
final class RunTests {
    private func tool(_ id: String, _ category: String? = "shell", _ status: String = "ok", title: String? = nil) -> TranscriptEvent {
        TranscriptEvent(id: id, kind: "tool", tool: TranscriptTool(category: category, title: title ?? "call " + id, status: status))
    }

    private func row(_ id: String, _ kind: String) -> TranscriptEvent { TranscriptEvent(id: id, kind: kind, text: "Text " + id) }

    private func page(_ events: [TranscriptEvent]) -> TranscriptPage {
        TranscriptPage(host: "workshop", unit: "planner", session_id: "s", events: events, before: "earlier", cursor: "next")
    }

    private func timeline(_ events: [TranscriptEvent]) throws -> ConversationTimeline {
        var timeline = ConversationTimeline()
        try timeline.apply(page(events), for: .tail)
        return timeline
    }

    private func ids(_ timeline: ConversationTimeline, revealing event: String? = nil) -> [String] {
        timeline.rows(revealing: event).map(\.id)
    }

    func testGrouping() throws {
        for kind in ["thinking", "assistant", "notice", "user", "future"] {
            let split = try timeline([tool("a"), tool("b"), row("between", kind), tool("c"), tool("d"), tool("e")])
            try expectEqual(ids(split), [ToolRun.key("a"), "between", ToolRun.key("c")])
            try expectEqual(split.events.count, 6)
        }
        try expectEqual(ids(try timeline([row("u", "user"), tool("a"), row("n", "thinking"), tool("b")])), ["u", "a", "n", "b"])
        try expectEqual(ids(ConversationTimeline()), [])

        var failing = try timeline([tool("a"), tool("b", "shell", "error"), tool("c", "read", "interrupted"),
                                    tool("d", "edit", "running"), row("r", "assistant")])
        try expectEqual(ids(failing), [ToolRun.key("a"), "b", "c", "r"])
        try failing.apply(page([tool("d", "edit", "error")]), for: .after("next"))
        try expectEqual(ids(failing), [ToolRun.key("a"), "b", "c", "d", "r"])
        failing.toggle(ToolRun.key("a"))
        try expectEqual(ids(failing), [ToolRun.key("a"), "a", "b", "c", "d", "r"])
        var exited = tool("b")
        exited.tool?.result = .init(exit: 2)
        try expectEqual(ids(try timeline([tool("a"), exited])), [ToolRun.key("a"), "b"])

        var browsing = try timeline([tool("a"), tool("b", "shell", "running"), row("r", "assistant")])
        browsing.browse(at: "r")
        try browsing.apply(page([tool("b", "shell", "error"), tool("c")]), for: .after("next"))
        try expectEqual(ids(browsing), [ToolRun.key("a"), "b", "r"])
        try expectEqual(browsing.pendingCount, 1)
        try expectEqual(browsing.rows().first, .run(ToolRun([tool("a"), tool("b", "shell", "error")]), open: false))
    }

    func testDisclosure() throws {
        var history = try timeline([row("u", "user"), tool("a"), tool("b")])
        let key = ToolRun.key("a")
        history.toggle(key)
        try expectEqual(ids(history), ["u", key, "a", "b"])
        try history.apply(page([tool("c")]), for: .after("next"))
        try expectEqual(ids(history), ["u", key, "a", "b", "c"])
        history.toggle("b")
        try expectTrue(history.expanded.contains("b"))
        try expectEqual(ids(history).count, 5)
        try history.apply(page([tool("z"), tool("y")]), for: .before("old"))
        try expectEqual(ids(history).first, ToolRun.key("z"))
        history.toggle(key)
        try expectEqual(Array(ids(history).suffix(2)), ["u", key])
        try expectEqual(history.expanded, ["b"])

        var replaced = try timeline([tool("a"), tool("b"), tool("c")])
        replaced.toggle(key)
        try replaced.apply(page([tool("b"), tool("c"), tool("d"), row("r", "assistant"), tool("e"), tool("f")]), for: .tail)
        try expectEqual(ids(replaced), [ToolRun.key("b"), "b", "c", "d", "r", ToolRun.key("e")])
        var other = page([tool("b"), tool("c")])
        other.session_id = "other"
        try replaced.apply(other, for: .tail)
        try expectEqual(ids(replaced), [ToolRun.key("b")])

        var grown = try timeline([tool("a")])
        grown.toggle("a")
        try grown.apply(page([tool("b")]), for: .after("next"))
        try expectEqual(ids(grown), [key, "a", "b"])
        grown.toggle(key)
        try expectEqual(ids(grown), [key])

        var evicted = try timeline((0..<300).map { tool("old-\($0)") })
        evicted.toggle(ToolRun.key("old-0"))
        try evicted.apply(page((0..<300).map { tool("new-\($0)") }), for: .after("next"))
        try expectEqual(evicted.events.first?.id, "old-200")
        try expectEqual(ids(evicted).count, ConversationTimeline.limit + 1)
        try evicted.apply(page((300..<700).map { tool("new-\($0)") }), for: .after("next"))
        try expectEqual(evicted.expanded, [])
        try expectEqual(ids(evicted).count, 1)
    }

    func testPaging() throws {
        let old = ToolRun.key("c"), head = ToolRun.key("a")
        var paged = try timeline([tool("c"), tool("d")])
        paged.toggle(old)
        paged.browse(at: old)
        try paged.apply(page([tool("a"), tool("b")]), for: .before("old"))
        try expectEqual(ids(paged), [head, "a", "b", "c", "d"])
        try expectEqual(paged.anchor, old)
        try expectEqual(paged.rowID(old), "c")
        try expectEqual(paged.rowID(head), head)
        paged.toggle(head)
        try expectEqual(paged.rowID(old), head)
        try expectEqual(paged.rowID("d"), head)

        try paged.apply(page((0..<ConversationTimeline.limit).map { tool("early-\($0)") }), for: .before("older"))
        try expectEqual(paged.events.last?.id, "c")
        try expectEqual(paged.rowID(old), ids(paged).first)
    }

    func testFind() async throws {
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false)
        await store.startDemo()
        defer { store.disconnect() }
        let detail = SessionDetailState(store: store, target: try UnitReference(host: "workshop", unit: "planner"))
        detail.open()
        try await eventually { !detail.loading }
        var loaded = page([row("u", "user"), tool("a", title: "needle one"), tool("b", "read", "error"), tool("c", title: "needle two"),
                           row("r", "assistant"), tool("d", title: "needle three"), tool("e")])
        loaded.session_id = detail.timeline?.session
        loaded.reset = true
        try store.transcripts.timeline.apply(loaded, for: .after("1"))
        let first = ToolRun.key("a"), second = ToolRun.key("d")
        let folded = ["u", first, "b", "r", second]
        try expectEqual(detail.rows.map(\.id), folded)
        var find = MessageFind()
        find.update("needle", events: detail.timeline?.events, lines: nil)
        try expectEqual(find.matches.map(\.id), ["a", "c", "d"])
        detail.revealMatch(find.current)
        try expectEqual(detail.rows.map(\.id), ["u", first, "a", "b", "c", "r", second])
        try expectEqual(detail.position, .message("a"))
        find.step(backward: true)
        detail.revealMatch(find.current)
        try expectEqual(detail.rows.map(\.id), ["u", first, "b", "r", second, "d", "e"])
        try expectEqual(detail.timeline?.expanded, [])
        detail.revealMatch(nil)
        try expectTrue(detail.folds("d") && !detail.folds("r"))
        try expectEqual(detail.rows.map(\.id), folded)
        try expectEqual(detail.position, .message(second))

        detail.revealMatch(find.current)
        detail.toggle(second)
        detail.toggle("d")
        try expectEqual(detail.timeline?.expanded, [])
        try expectEqual(detail.rows.map(\.id), ["u", first, "b", "r", second, "d", "e"])
        detail.revealMatch(nil)
        try expectEqual(detail.rows.map(\.id), folded)
        detail.toggle(second)
        detail.revealMatch(find.current)
        detail.toggle(second)
        detail.revealMatch(nil)
        try expectEqual(detail.rows.map(\.id), folded)
        detail.beginScroll()
        detail.proximity(atBottom: false)
        detail.visible(first)
        await detail.endScroll()
        detail.close()
        detail.open()
        try expectEqual(detail.position, .message(first))
        try expectEqual(detail.rowID("b"), "b")
    }

    func testSummaries() throws {
        func text(_ calls: [TranscriptEvent]) -> String { ToolRun(calls).summary.text }
        let copy: [(String?, String, String)] = [
            ("shell", "Ran 1 shell command", "Ran 2 shell commands"), ("read", "Read 1 file", "Read 2 files"),
            ("edit", "Edited 1 file", "Edited 2 files"), ("search", "Searched 1 time", "Searched 2 times"),
            ("web", "Fetched 1 page", "Fetched 2 pages"), ("task", "Started 1 agent", "Started 2 agents"),
            ("plan", "Updated the plan", "Updated the plan"), (nil, "Used 1 tool", "Used 2 tools")
        ]
        for (category, one, two) in copy {
            try expectEqual(text([tool("a", category)]), one)
            try expectEqual(text([tool("a", category), tool("b", category)]), two)
        }
        try expectEqual(text([tool("a"), tool("b", "read"), tool("c"), tool("d", "search"), tool("e", "read"), tool("f", "unheard")]),
                        "Ran 2 shell commands, read 2 files, searched 1 time, used 1 tool")
        try expectEqual(text([tool("a", "other"), tool("b", nil), tool("c", "unheard")]), "Used 3 tools")
        var calls = [tool("a", "shell", "running", title: "first"), tool("b", "shell", "running", title: "second"),
                     tool("c", "shell", "error"), tool("d", "shell", "interrupted"), tool("e")]
        let busy = ToolRun(calls).summary
        try expectEqual(busy, .init(text: "Ran 5 shell commands", failed: 1, interrupted: 1, running: "second"))
        try expectEqual(busy.label, "Ran 5 shell commands · 1 failed · 1 interrupted · Running second")
        calls[1].tool?.status = "ok"
        try expectEqual(ToolRun(calls).summary.running, "first")
        calls[0].tool?.status = "ok"
        try expectNil(ToolRun(calls).summary.running)
        try expectEqual(ChatTurn(calls[3]).heading, "call d · Interrupted")
    }

    func testNotes() async throws {
        func note(_ text: String) -> ChatTurn { ChatTurn(TranscriptEvent(id: "n", kind: "thinking", text: text)) }
        try expectNil(note(String(repeating: "é", count: 600)).preview)
        try expectTrue(note(String(repeating: "é", count: 601)).preview != nil)
        try expectNil(ChatTurn(TranscriptEvent(id: "a", kind: "assistant", text: String(repeating: "a", count: 601))).preview)
        let mixed = try require(note("# Plan\n\n- **one**\n\n```\ncode\n```\n\n" + String(repeating: "word ", count: 200)).preview)
        try expectTrue(String(mixed.characters).hasPrefix("Plan\n- one\ncode\nword"))
        let many = note((0..<200).map { "Paragraph \($0) of a note" }.joined(separator: "\n\n"))
        try expectTrue(try require(many.preview).characters.count < 700 && many.blocks.count == 200)

        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false)
        await store.startDemo()
        defer { store.disconnect() }
        let detail = SessionDetailState(store: store, target: try UnitReference(host: "workshop", unit: "planner"))
        detail.open()
        try await eventually { !detail.loading }
        detail.visible("thought")
        try expectNil(detail.toggle("thought"))
        try expectEqual(detail.toggle("thought"), "thought")
        detail.visible("ask")
        detail.toggle("thought")
        try expectNil(detail.toggle("thought"))

        var partial = row("n", "thinking")
        partial.truncated = true
        var history = try timeline([partial])
        partial.truncated = false
        partial.text = String(repeating: "word ", count: 200)
        try history.apply(page([partial]), for: .full("n"))
        try expectEqual(history.expanded, ["n"])
    }

    func testTally() throws {
        var history = try timeline([row("u1", "user"), tool("a"), row("u2", "user"), tool("b"), row("n", "thinking"), tool("c")])
        try expectEqual(history.turnToolCalls, 2)
        try history.apply(page([tool("d")]), for: .after("next"))
        try expectEqual(history.turnToolCalls, 3)
        var browsing = history
        browsing.browse(at: "a")
        try browsing.apply(page([row("u3", "user")]), for: .after("next"))
        try expectEqual(browsing.turnToolCalls, 0)
        try history.apply(page([row("u3", "user")]), for: .after("next"))
        try expectEqual(history.turnToolCalls, 0)
    }
}
