import XCTest
import SwiftUI
@testable import Airship

@MainActor final class ConversationSearchTests: XCTestCase {
    func testLocalFindCountsOccurrencesAndWraps() {
        let find = ConversationFind()
        let items = [ChatItem(TranscriptEvent(id: "first", kind: "assistant", text: "Retry then RETRY")),
                     ChatItem(TranscriptEvent(id: "second", kind: "tool", tool: TranscriptTool(title: "retry command")))]
        find.query = "retry"; find.update(items)
        XCTAssertEqual(find.matches.count, 3)
        XCTAssertEqual(find.current?.event, "first")
        find.step(-1); XCTAssertEqual(find.current?.event, "second")
        find.step(1); XCTAssertEqual(find.selected, 0)
        find.query = "absent"; find.update(items); XCTAssertTrue(find.matches.isEmpty)
        find.step(1); XCTAssertNil(find.current)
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
        let find = ConversationFind(); find.query = "retry"; find.update(history.items)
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
        let hit = HistoryHit(host: "studio", unit: "planner", session_id: "synthetic", event_id: "one", snippet: "☀ Straße", ranges: [[2, 8]])
        let rich = FindText.snippet(hit, query: "STRASSE")
        XCTAssertEqual(String(rich.characters), hit.snippet)
        XCTAssertEqual(rich.runs.filter { $0.swiftUI.underlineStyle != nil }.map { String(rich[$0.range].characters) }, ["Straße"])
        XCTAssertEqual(rich.runs.first { $0.swiftUI.underlineStyle != nil }?.swiftUI.underlineStyle, .single)
    }
    func testServerScalarRangesAccountForEmojiAndCombiningScalars() {
        let hit = HistoryHit(host: "studio", unit: "planner", session_id: "synthetic", event_id: "two",
                             snippet: "😀 e\u{301} Straße!", ranges: [[5, 11]])
        let rich = FindText.snippet(hit, query: "STRASSE")
        XCTAssertEqual(String(rich.characters), hit.snippet)
        XCTAssertEqual(rich.runs.filter { $0.swiftUI.underlineStyle != nil }.map { String(rich[$0.range].characters) }, ["Straße"])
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
