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
        let survivor = ToolRun.key(bounded.items[0].id)
        precondition(bounded.items.count <= 500 && ids(bounded).first == survivor && ids(bounded).count == bounded.items.count + 1, "an open run folded past retention")
        precondition(bounded.expanded == [survivor], "evicted calls kept their run state")
        bounded.toggle(survivor)
        bounded.apply((800..<1200).map { tool("new-\($0)") })
        precondition(ids(bounded).count == 1 && bounded.expanded.isEmpty, "trimming opened a folded run")
        bounded.toggle(ids(bounded)[0])
        bounded.apply([row("end", "user")] + (0..<399).map { tool("next-\($0)") })
        bounded.apply((399..<800).map { tool("next-\($0)") })
        precondition(ids(bounded).count == 1 && bounded.expanded.isEmpty, "an evicted run left its state to the next one")

        let back = ChatRunHarness.history((0..<100).map { tool("tail-\($0)") })
        back.toggle(ToolRun.key("tail-0")); back.browse()
        for page in 0..<2 {
            back.prepend(TranscriptPage(session_id: "synthetic", events: (0..<300).map { tool("page-\(page)-\($0)") }))
        }
        precondition(back.items.count == 500 && !back.items.contains { $0.id.hasPrefix("tail") } && ids(back).count == 501, "paging back past retention folded an open run")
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
        history.toggle(second, revealing: "d"); history.toggle("d", revealing: "d")
        precondition(history.expanded.isEmpty, "a click on a run or call that find holds open saved it as open")
        history.toggle(second)
        history.toggle(second, revealing: "d")
        precondition(history.expanded.isEmpty && history.folds("d"), "a click on an open run that find also holds did not close it")
    }

    static func summaries() {
        func text(_ calls: [TranscriptEvent]) -> String { ToolRun(calls.map(ChatItem.init)).summary().text }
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
        let calls = [tool("a", "shell", "running", title: "first"), tool("b", "shell", "running", title: "second"), tool("c", "shell", "error"), tool("d", "shell", "interrupted"), tool("e"), tool("f", "shell", "unconfirmed")].map(ChatItem.init)
        let busy = ToolRun(calls).summary()
        precondition(busy == .init(text: "Ran 6 shell commands", failed: 1, interrupted: 1, unconfirmed: 1, active: true, running: "second"))
        calls[1].update(tool("b", title: "second")); calls[0].update(tool("a", title: "first"))
        let done = ToolRun(calls).summary()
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

    static func line(_ data: String, tokens: String = "") throws -> TranscriptEvent {
        let frame = #"{"schema":"airship/v1","event":{"type":"transcript","data":\#(data)\#(tokens)}}"#
        guard case .event(let event) = TranscriptParser.parse(Data(frame.utf8)) else { throw NSError(domain: "Unreadable line: " + frame, code: 1) }
        return event
    }

    static func agent(_ id: String, _ status: String, _ progress: String?) throws -> TranscriptEvent {
        try line(#"{"id":"\#(id)","kind":"tool","tool":{"category":"task","title":"Check \#(id)","status":"\#(status)""# + (progress.map { #","progress":"# + $0 } ?? "") + "}}")
    }

    @MainActor static func agents() throws {
        func shown(_ event: TranscriptEvent, live: Bool = true) -> [String?] {
            [event.tool?.state(live: live), event.tool?.statusLabel(live: live), event.tool?.progressLine]
        }
        let busy = #"{"steps":12,"latest":"cargo check","status":"running"}"#, progress = "12 tool calls · cargo check"
        for status in ["running", "ok"] {
            let running = try agent("a", status, busy)
            precondition(shown(running) == ["running", "Running", progress], "a running agent under a call that is \(status)")
            precondition(shown(running, live: false) == ["stopped", "Stopped", progress], "an agent outlived its unit")
        }
        let finished = try agent("a", "ok", #"{"steps":1,"latest":"Read notes","status":"ok"}"#)
        precondition(shown(finished) == ["ok", "Done", "1 tool call · Read notes"] && shown(finished, live: false) == shown(finished))
        let failed = try agent("b", "ok", #"{"steps":3,"status":"error"}"#)
        precondition(shown(failed) == ["error", "Failed", "3 tool calls"], "a failed agent under a call that returned")
        let refused = try agent("a", "error", #"{"steps":3,"status":"ok"}"#)
        precondition(shown(refused)[0] == "error", "a failed call hid behind its agent")
        for plain in [nil, "null", "{}", "7", #"{"steps":"many","latest":4,"status":"future"}"#] {
            let event = try agent("a", "ok", plain)
            precondition(shown(event) == ["ok", "Done", nil], "progress \(plain ?? "absent") changed the row")
        }
        precondition(tool("s", "shell", "running").tool?.state(live: false) == "running", "another tool took the agent rule")

        let history = history([row("u", "user"), tool("first"), try agent("a", "ok", busy), try agent("b", "ok", busy)])
        func summary(live: Bool = true) -> ToolRun.Summary? {
            history.rows().lazy.compactMap { if case .run(let run, _) = $0.content { run.summary(live: live) } else { nil } }.first
        }
        let run = ToolRun.key("first")
        precondition(ids(history) == ["u", run] && summary()?.active == true && summary()?.running == "Check b · " + progress, "a folded run hid its running agent")
        precondition(summary(live: false)?.active == false && summary(live: false)?.running == nil, "a folded run kept a spinner for a stopped unit")
        var update = failed
        update.update_only = true
        history.receive([update])
        precondition(ids(history) == ["u", run, "b"] && summary()?.failed == 1 && summary()?.running == "Check a · " + progress, "a failed agent stayed folded")
        history.receive([finished])
        precondition(summary()?.active == false)

        let chat = ChatSession()
        precondition(chat.agentsLive(Unit(activity: "working")) && chat.agentsLive(Unit(activity: "idle")) && !chat.agentsLive(nil))
        for ended in ["stopped", "done", "failed"] { precondition(!chat.agentsLive(Unit(activity: ended)), "an agent runs in a unit that is \(ended)") }
        chat.contextSession = "earlier"
        precondition(!chat.agentsLive(Unit(activity: "working")), "an agent runs in an earlier conversation")
    }

    static func agentPaging() throws {
        func progress(_ steps: Int, _ status: String) -> String { #"{"steps":\#(steps),"latest":"step \#(steps)","status":"\#(status)"}"# }
        let started = try agent("a", "ok", progress(3, "running")), further = try agent("a", "ok", progress(7, "running"))
        let finished = try agent("a", "ok", progress(9, "ok")), failed = try agent("a", "ok", progress(9, "error"))
        let waiting = try agent("a", "running", progress(3, "running")), returned = try agent("a", "ok", nil)
        let cases: [(String, page: TranscriptEvent, update: TranscriptEvent, kept: TranscriptEvent)] = [
            ("a finished agent", started, finished, finished), ("a failed agent", started, failed, failed),
            ("an agent further along", started, further, further), ("an agent under a running call", waiting, further, further),
            ("a returned call", waiting, returned, returned),
            ("a newer page", further, started, further), ("a finished page", finished, further, finished)
        ]
        for (name, page, update, kept) in cases {
            for onScreen in [false, true] {
                let history = history([row("u", "user")] + (onScreen ? [started] : []))
                history.browse()
                var event = update
                event.update_only = true
                history.receive([event])
                precondition(history.items.count == (onScreen ? 2 : 1) && history.pending == 0)
                history.prepend(TranscriptPage(session_id: "synthetic", events: [page]))
                let place = "\(name), \(onScreen ? "on screen" : "held")"
                precondition(history.items.map(\.id) == ["a", "u"], "paging misplaced \(place)")
                precondition(history.items[0].event.tool == kept.tool, "paging lost the newest progress of \(place)")
                precondition(history.deferredBytes == 0, "paging kept a deferred update for \(place)")
            }
        }
    }

    static func figures() throws {
        for (count, text) in [(1, "1"), (999, "999"), (1000, "1.0k"), (1049, "1.0k"), (1050, "1.1k"), (57_912, "57.9k"), (200_000, "200.0k"),
                              (999_949, "999.9k"), (999_950, "1.0M"), (1_000_000, "1.0M"), (1_250_000, "1.3M"), (Int.max, "9223372036854.8M")] {
            precondition(TurnFigures.tokens(count) == text, "\(count) reads \(TurnFigures.tokens(count))")
        }
        precondition(TurnFigures.output(57_912) == "↓ 57.9k tokens" && TurnFigures.output(1) == "↓ 1 token")
        precondition([nil, 0, -1].allSatisfy { TurnFigures.output($0) == nil })
        precondition(TurnFigures.context(410_000, of: 1_000_000) == "41% of 1.0M" && TurnFigures.context(1, of: 200_000) == "<1% of 200.0k")
        precondition(TurnFigures.context(Int.max, of: 1) == "999% of 1")
        for (used, window) in [(nil, 200_000), (4000, nil), (0, 200_000), (4000, 0)] as [(Int?, Int?)] {
            precondition(TurnFigures.context(used, of: window) == nil, "a missing context figure was shown")
        }

        func page(_ tokens: String) throws -> TranscriptPage {
            let frame = #"{"schema":"airship/v1","ok":true,"data":{"session_id":"synthetic","events":[{"id":"u","kind":"user","text":"Go"}]\#(tokens)}}"#
            guard case .page(let page) = TranscriptParser.parse(Data(frame.utf8)) else { throw NSError(domain: "Unreadable page", code: 1) }
            return page
        }
        let history = ChatHistory(), reply = #"{"id":"r","kind":"assistant","text":"Working"}"#
        history.reconcile(try page(#","turn_output_tokens":120"#))
        precondition(history.turnOutputTokens == 120)
        history.receive([try line(reply, tokens: #","turn_output_tokens":57912"#)])
        history.receive([])
        precondition(history.turnOutputTokens == 57_912 && history.items.count == 2, "a follow line lost the turn's tokens")
        history.browse()
        history.receive([try line(#"{"id":"r2","kind":"assistant"}"#, tokens: #","turn_output_tokens":58000"#)])
        precondition(history.turnOutputTokens == 58_000 && history.pending == 1, "browsing held back the count")
        for bad in ["", #","turn_output_tokens":null"#, #","turn_output_tokens":"many""#] {
            history.receive([try line(reply, tokens: bad)])
            precondition(history.turnOutputTokens == nil, "an absent count kept the last one")
            history.reconcile(try page(#","turn_output_tokens":120"#))
            history.reconcile(try page(bad))
            precondition(history.turnOutputTokens == nil)
        }
        history.reconcile(try page(#","turn_output_tokens":120"#))
        history.reset()
        precondition(history.turnOutputTokens == nil)
    }

    @MainActor static func main() async throws {
        grouping()
        disclosure()
        find()
        summaries()
        notes()
        tally()
        try agents()
        try agentPaging()
        try figures()
        print("Tool runs group, open, count and reveal matches; long notes fold")
    }
}
