import XCTest
import SwiftUI
@testable import Airship

@MainActor final class ConversationSearchTests: XCTestCase {
    func testHistorySelectionEchoPreservesContextAndFind() async {
        let shell = ShellState.shared
        let selected = shell.panel.id, page = shell.page, autofocus = shell.terminalAutofocus
        defer { shell.panel.id = selected; shell.page = page; shell.terminalAutofocus = autofocus }
        for live in [false, true] {
            let cli = MockCLI(fixtures: nil)
            cli.useChatResponse("transcript", .success(.object(["events": .array([])])))
            let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"], runner: cli)
            defer { store.shutdown() }
            if live { store.frames["box-a"] = HostStatus(id: "box-a", units: [Unit(name: "worker", activity: "working")]) }
            let hit = HistoryHit(host: "box-a", unit: "worker", session_id: "earlier", event_id: "anchor", snippet: "retry")
            store.chat.find.query = "retry"
            store.openHistoryHit(hit)
            let target = store.terminal!
            store.chat.draft = "  Keep the live draft.\n"
            for _ in 0..<3 { shell.activate(shell.shownKey(store), store, focusTerminal: false) }
            XCTAssertEqual(store.terminal, target); XCTAssertEqual(store.historyHit, hit)
            XCTAssertTrue(store.chat.find.open); XCTAssertEqual(store.chat.find.query, "retry")
            await store.chat.showHit(hit, target: target, store: store)
            shell.activate(shell.shownKey(store), store, focusTerminal: false)
            XCTAssertEqual(store.chat.contextSession, hit.session_id); XCTAssertEqual(store.chat.contextAnchor, hit.event_id)
            XCTAssertFalse(ShellActions.enabled(.interruptTurn, store)); XCTAssertFalse(ShellActions.enabled(.chatSend, store))
            ShellActions.perform(.interruptTurn, store); ShellActions.perform(.chatSend, store)
            XCTAssertTrue(store.chat.find.open); XCTAssertEqual(store.chat.draft, "  Keep the live draft.\n")
            XCTAssertFalse(cli.calls.contains { ["send", "interrupt", "start", "attach"].contains($0.first ?? "") || $0.contains("--follow") })
            shell.activate(RowID.page(.moves).key, store, focusTerminal: false)
            XCTAssertNil(store.terminal); XCTAssertNil(store.historyHit); XCTAssertFalse(store.chat.find.open)
        }
    }

    func testLocalFindCountsOccurrencesAndWraps() {
        let find = ConversationFind()
        let items = [ChatItem(TranscriptEvent(id: "first", kind: "assistant", text: "Retry then RETRY")),
                     ChatItem(TranscriptEvent(id: "second", kind: "tool", tool: TranscriptTool(title: "retry command")))]
        find.query = "retry"; find.show(items)
        XCTAssertEqual(find.matches.count, 3)
        XCTAssertEqual(find.current?.event, "first")
        find.step(-1); XCTAssertEqual(find.current?.event, "second")
        find.step(1); XCTAssertEqual(find.selected, 0)
        find.close()
        var reads = 0
        func revised() -> [ChatItem] { reads += 1; return [items[1]] }
        for _ in 0..<10 { find.update(revised()) }
        XCTAssertEqual(reads, 0)
        find.show(revised())
        XCTAssertEqual(find.matches.count, 1)
        XCTAssertEqual(find.current?.event, "second")
        find.query = "absent"; find.update(items); XCTAssertTrue(find.matches.isEmpty)
        find.step(1); XCTAssertNil(find.current)
    }

    func testFindStepsThroughDisplayedToolFieldsAndKeepsTheSelectedResult() throws {
        let input = try JSONDecoder().decode(TranscriptTool.Input.self, from: Data(#"{"cmd":"😀 retry RETRY"}"#.utf8))
        let diff = "-retry\n+retry", output = "Retry now"
        let tool = TranscriptTool(name: "retry", input: input, result: .init(text: output, diff: diff))
        let item = ChatItem(TranscriptEvent(id: "tool", kind: "tool", text: "hidden retry", tool: tool))
        let find = ConversationFind()
        find.query = "retry"
        find.show([item])
        XCTAssertEqual(find.matches.count, 6)
        let fields: [(FeedMatch.Field, String, Int)] = [
            (.title, "retry", 0), (.input, input.text, 0), (.input, input.text, 1),
            (.diff, diff, 0), (.diff, diff, 1), (.output, output, 0)
        ]
        for (field, value, ordinal) in fields {
            let hit = try XCTUnwrap(find.current)
            XCTAssertEqual(hit.field, field)
            XCTAssertEqual(hit.ordinal, ordinal)
            XCTAssertEqual((value as NSString).substring(with: hit.range).lowercased(), "retry")
            find.step(1)
        }
        find.step(-1)
        let outputHit = find.current
        var revised = item.event
        revised.tool?.title = "run"
        revised.tool?.input = try JSONDecoder().decode(TranscriptTool.Input.self, from: Data("{}".utf8))
        item.update(revised)
        find.update([item])
        XCTAssertEqual(find.matches.count, 3)
        XCTAssertEqual(find.current, outputHit)
        find.query = "{}"
        find.update([item])
        XCTAssertTrue(find.matches.isEmpty)
        revised.tool?.input = try JSONDecoder().decode(TranscriptTool.Input.self, from: Data(#"{"preview":"{}"}"#.utf8))
        item.update(revised)
        find.update([item])
        XCTAssertEqual(find.current?.field, .input)
    }

    func testToolFieldsShareTheEventMatchBudget() {
        let many = String(repeating: "x", count: 900)
        let tool = TranscriptTool(title: "run", result: .init(text: many, diff: many))
        let find = ConversationFind()
        find.query = "x"
        find.show([ChatItem(TranscriptEvent(id: "call", kind: "tool", tool: tool)),
                   ChatItem(TranscriptEvent(id: "next", kind: "assistant", text: "x"))])
        XCTAssertEqual(find.matches.count, 1001)
        find.step(-1)
        XCTAssertEqual(find.current?.event, "next")
        find.step(-1)
        XCTAssertEqual(find.current?.field, .output)
        XCTAssertEqual(find.current?.ordinal, 99)
    }

    func testFindUsesNativeUTF16RangesWithoutBreakingEmoji() {
        let text = "☀️ Retry 👩🏽‍💻 RETRY"
        let ranges = FindText.ranges(text, "retry")
        XCTAssertEqual(ranges.count, 2)
        for range in ranges { XCTAssertEqual((text as NSString).substring(with: range).lowercased(), "retry") }
        XCTAssertTrue(FindText.ranges(text, ".*").isEmpty)
    }
    func testFindRespectsRetainedWindow() {
        let history = ChatHistory()
        history.apply((0..<500).map { TranscriptEvent(id: "event-\($0)", kind: "assistant", text: "retry \($0)") })
        let find = ConversationFind(); find.query = "retry"; find.show(history.items)
        XCTAssertEqual(find.matches.count, ChatHistory.limit)
        XCTAssertEqual(find.current?.event, "event-100")
    }
    func testHistoricalConversationCannotSendPreservedDraft() {
        let cli = MockCLI(fixtures: nil)
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"], runner: cli)
        let term = TermTarget(host: "studio", target: "planner", title: "planner")
        store.terminal = term
        store.chat.contextSession = "synthetic-session"
        store.chat.draft = "Preserved live draft"
        store.chat.send(term, store: store)
        XCTAssertFalse(cli.calls.contains { $0.first == "send" })
        XCTAssertEqual(store.chat.draft, "Preserved live draft")
    }

    func testServerScalarRangesHighlightUnicodeExpansion() {
        for (snippet, range) in [("☀ Straße", [2, 8]), ("😀 e\u{301} Straße!", [5, 11])] {
            let hit = HistoryHit(host: "studio", unit: "planner", session_id: "synthetic", event_id: "one",
                                 snippet: snippet, ranges: [range])
            let rich = FindText.snippet(hit, query: "STRASSE")
            XCTAssertEqual(String(rich.characters), hit.snippet)
            XCTAssertEqual(rich.runs.filter { $0.swiftUI.underlineStyle != nil }.map { String(rich[$0.range].characters) }, ["Straße"])
            XCTAssertEqual(rich.runs.first { $0.swiftUI.underlineStyle != nil }?.swiftUI.underlineStyle, .single)
        }
    }

    func testMalformedServerRangesDoNotHighlightUnrelatedText() {
        let hit = HistoryHit(host: "studio", unit: "planner", session_id: "synthetic", event_id: "three",
                             snippet: "😀 retry", ranges: [[], [0], [-1, 3], [4, 2], [0, 99], [2, 2]])
        let rich = FindText.snippet(hit, query: "retry")
        XCTAssertEqual(String(rich.characters), hit.snippet)
        XCTAssertFalse(rich.runs.contains { $0.swiftUI.underlineStyle != nil })
    }

    func testLocalFindUnderlinesMatchesAndRetainsCurrentNativeStyle() {
        let text = "😀 retry then retry"
        let matches = FindText.ranges(text, "retry")
        let rich = FindText.highlighted(text, query: "retry", current: matches[1])
        let marked = rich.runs.filter { $0.swiftUI.underlineStyle != nil }
        XCTAssertEqual(marked.map { String(rich[$0.range].characters) }, ["retry", "retry"])
        XCTAssertEqual(marked.map { $0.appKit.underlineStyle }, [.single, .double])
    }

}
