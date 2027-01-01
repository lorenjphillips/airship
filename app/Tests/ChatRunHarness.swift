import AppKit

@main struct ChatRunHarness {
    static func tool(_ id: String, _ category: String? = "shell", _ status: String = "ok", title: String? = nil) -> TranscriptEvent {
        TranscriptEvent(id: id, kind: "tool", tool: TranscriptTool(category: category, title: title ?? "call " + id, status: status))
    }

    static func row(_ id: String, _ kind: String) -> TranscriptEvent { TranscriptEvent(id: id, kind: kind, text: "Text " + id) }

    static func history(_ events: [TranscriptEvent]) -> ChatHistory {
        let history = ChatHistory()
        history.replace(TranscriptPage(session_id: "synthetic", events: events))
        return history
    }

    static func ids(_ history: ChatHistory, revealing event: String? = nil) -> [String] {
        history.rows(revealing: event).map(\.id)
    }

    static func grouping() {
        for kind in ["thinking", "assistant", "notice", "user"] {
            let split = history([tool("a"), tool("b"), row("between", kind), tool("c"), tool("d"), tool("e")])
            precondition(ids(split) == [ToolRun.key("a"), "between", ToolRun.key("c")], "\(kind) did not split the run")
            precondition(split.items.count == 6)
        }
        let single = history([row("u", "user"), tool("a"), row("n", "thinking"), tool("b")])
        precondition(ids(single) == ["u", "a", "n", "b"], "a lone call lost its plain row")
        precondition(ids(ChatHistory()).isEmpty)

        let failing = history([tool("a"), tool("b", "shell", "error"), tool("c", "read", "interrupted"), tool("d", "edit", "running"), row("r", "assistant")])
        precondition(ids(failing) == [ToolRun.key("a"), "b", "c", "r"], "failed or interrupted calls are hidden")
        precondition(failing.rows().map(\.gap) == [6, 6, 14, 20], "the gap after a folded run comes from its last call")
        failing.apply([tool("d", "edit", "error")])
        precondition(ids(failing) == [ToolRun.key("a"), "b", "c", "d", "r"], "a late failure stays hidden")
        failing.toggle(ToolRun.key("a"))
        precondition(ids(failing) == [ToolRun.key("a"), "a", "b", "c", "d", "r"], "an open run must show each call once and in order")
    }

    static func disclosure() {
        let history = history([row("u", "user"), tool("a"), tool("b")])
        let key = ToolRun.key("a")
        history.toggle(key)
        precondition(ids(history) == ["u", key, "a", "b"])
        history.apply([tool("c")])
        precondition(ids(history) == ["u", key, "a", "b", "c"], "growth closed an open run")
        history.toggle("b")
        precondition(history.expanded.contains("b") && ids(history).count == 5, "a call's details share the run's state")
        history.prepend(TranscriptPage(session_id: "synthetic", events: [tool("z"), tool("y")]))
        precondition(ids(history).first == ToolRun.key("z"), "earlier calls did not form their own run before the user row")
        history.toggle(key)
        precondition(ids(history).suffix(2) == ["u", key] && history.expanded == ["b"], "closing a run left it open")

        let paged = ChatRunHarness.history([tool("c"), tool("d")])
        paged.toggle(ToolRun.key("c")); paged.browse()
        paged.scrollAnchor = ToolRun.key("c")
        paged.prepend(TranscriptPage(session_id: "synthetic", events: [tool("a"), tool("b")]))
        precondition(ids(paged) == [ToolRun.key("a"), "a", "b", "c", "d"], "paging closed an open run")
        precondition(paged.rowID(ToolRun.key("c")) == "c" && paged.rowID(ToolRun.key("a")) == ToolRun.key("a"), "paging moved the reader to the head of an open run")
        precondition(paged.summaryID(ToolRun.key("c")) == ToolRun.key("a"), "a selected summary lost the run that absorbed it")
        paged.toggle(ToolRun.key("a"))
        precondition(paged.rowID(ToolRun.key("c")) == ToolRun.key("a"), "a folded run hid its anchor")
        paged.toggle(ToolRun.key("a"))
        paged.reconcile(TranscriptPage(session_id: "other", events: [tool("c"), tool("d")]))
        precondition(paged.scrollAnchor == ToolRun.key("c") && paged.browsing, "a summary anchor did not survive reconnection")

        let grown = ChatRunHarness.history([tool("a")])
        grown.toggle("a")
        grown.apply([tool("b")])
        precondition(ids(grown) == [ToolRun.key("a"), "a", "b"], "a second call hid details that were open")
        grown.toggle(ToolRun.key("a"))
        precondition(ids(grown) == [ToolRun.key("a")])

        let bounded = ChatRunHarness.history((0..<400).map { tool("old-\($0)") })
        bounded.toggle(ToolRun.key("old-0"))
        bounded.apply((0..<400).map { tool("new-\($0)") })
        bounded.apply((400..<800).map { tool("new-\($0)") })
        precondition(bounded.items.count <= 500 && bounded.expanded.isEmpty, "evicted calls kept their run state")
    }

    @MainActor static func find() {
        let history = history([row("u", "user"), tool("a", title: "needle one"), tool("b", "read", "error"), tool("c", title: "needle two"),
                               row("r", "assistant"), tool("d", title: "needle three"), tool("e")])
        let find = ConversationFind()
        find.show(history.items)
        find.query = "needle"
        find.update(history.items, scroll: true)
        let found = find.matches
        precondition(found.map(\.event) == ["a", "c", "d"])
        let first = ToolRun.key("a"), second = ToolRun.key("d")
        precondition(ids(history, revealing: find.current?.event) == ["u", first, "a", "b", "c", "r", second])
        find.step(1); find.step(1)
        precondition(ids(history, revealing: find.current?.event) == ["u", first, "b", "r", second, "d", "e"], "a run stayed open after its match was left")
        precondition(history.expanded.isEmpty && find.matches == found, "find changed saved state or its own matches")
        precondition(history.rowID("c") == first && history.rowID("c", revealing: "a") == "c" && history.rowID("b") == "b" && history.rowID("u") == "u")
        precondition(history.folds("c") && !history.folds("r"))
    }

    static func summaries() {
        func text(_ calls: [TranscriptEvent]) -> String { ToolRun(calls.map(ChatItem.init)).summary.text }
        let copy: [(String?, String, String)] = [
            ("shell", "Ran 1 shell command", "Ran 2 shell commands"), ("read", "Read 1 file", "Read 2 files"),
            ("edit", "Edited 1 file", "Edited 2 files"), ("search", "Searched 1 time", "Searched 2 times"),
            ("web", "Fetched 1 page", "Fetched 2 pages"), ("task", "Started 1 agent", "Started 2 agents"),
            ("plan", "Updated the plan", "Updated the plan"), ("other", "Used 1 tool", "Used 2 tools"), (nil, "Used 1 tool", "Used 2 tools")
        ]
        for (category, one, two) in copy {
            precondition(text([tool("a", category)]) == one && text([tool("a", category), tool("b", category)]) == two, "summary copy for \(category ?? "none")")
        }
        precondition(text([tool("a"), tool("b", "read"), tool("c"), tool("d", "search"), tool("e", "read"), tool("f", "unheard")])
            == "Ran 2 shell commands, read 2 files, searched 1 time, used 1 tool")
        precondition(text([tool("a", "other"), tool("b", nil), tool("c", "unheard")]) == "Used 3 tools")
        let calls = [tool("a", "shell", "running", title: "first"), tool("b", "shell", "running", title: "second"), tool("c", "shell", "error"), tool("d", "shell", "interrupted"), tool("e")].map(ChatItem.init)
        let busy = ToolRun(calls).summary
        precondition(busy == .init(text: "Ran 5 shell commands", failed: 1, interrupted: 1, active: true, running: "second"))
        calls[1].update(tool("b", title: "second")); calls[0].update(tool("a", title: "first"))
        let done = ToolRun(calls).summary
        precondition(!done.active && done.running == nil)
    }

    @MainActor static func notes() {
        precondition(!ProgressNote.folds(String(repeating: "é", count: 600)) && ProgressNote.folds(String(repeating: "é", count: 601)))
        func view(_ text: String) -> MessageTextView {
            let view = MessageTextView.make()
            view.show(.markdown(PreparedMarkdown(.parse(text)), MarkdownStyle(tone: "text2")))
            return view
        }
        let four = view((0..<4).map { "Line \($0)" }.joined(separator: "\n")).height(for: 600)
        for text in [String(repeating: "Synthetic words. ", count: 120), "Intro\n```\n" + String(repeating: "code\n", count: 200) + "```"] {
            let note = view(text), full = note.height(for: 600)
            note.limit(ProgressNote.previewLines)
            let folded = note.height(for: 600)
            precondition(folded > 0 && folded <= four * 1.5 && folded < full / 2, "a long note shows \(folded) of \(full) points")
            note.limit(0)
            precondition(note.height(for: 600) == full, "opening a note did not restore its full height")
        }
    }

    static func tally() {
        let history = history([row("u1", "user"), tool("a"), row("u2", "user"), tool("b"), row("n", "thinking"), tool("c")])
        precondition(history.turnToolCalls == 2)
        history.apply([tool("d")])
        precondition(history.turnToolCalls == 3)
        history.apply([row("u3", "user")])
        precondition(history.turnToolCalls == 0)
    }

    @MainActor static func main() async throws {
        grouping()
        disclosure()
        find()
        summaries()
        notes()
        tally()
        print("Tool runs group, open, count and reveal matches; long notes fold")
    }
}
