import SwiftUI

enum ChatScrollHarness {
    static func sample(_ y: CGFloat, height: CGFloat = 10000, viewport: CGFloat = 600) -> ChatScrollRegion {
        ChatScrollRegion(ScrollGeometry(contentOffset: CGPoint(x: 0, y: y),
                                        contentSize: CGSize(width: 720, height: height),
                                        contentInsets: EdgeInsets(),
                                        containerSize: CGSize(width: 720, height: viewport)))
    }

    @MainActor static func run() {
        var height: CGFloat = 600
        var writes = 0
        for index in 0..<100000 {
            let measured: CGFloat = index.isMultiple(of: 2) ? 720.25 : 720.75
            if let next = ChatLayout.heightChange(from: height, to: measured) {
                height = next
                writes += 1
            }
        }
        precondition(writes == 1 && height == 721)
        precondition(ChatLayout.heightChange(from: height, to: 480) == 480)
        precondition(ChatLayout.heightChange(from: height, to: .infinity) == nil)
        precondition(ChatLayout.heightChange(from: height, to: .nan) == nil)

        let history = ChatHistory()
        let scroll = ChatScroll()
        let rows = (0..<400).map { TranscriptEvent(id: "row-\($0)", kind: "assistant", text: "Message \($0)") }
        history.replace(TranscriptPage(events: rows, before: "older"))
        let revision = history.revision
        var pages = 0
        func move(_ region: ChatScrollRegion) {
            scroll.moved(to: region, history: history) { pages += 1 }
        }
        func phase(_ phase: ScrollPhase, _ region: ChatScrollRegion, context: Bool = false) {
            scroll.phase(phase, at: region, history: history, context: context) { pages += 1 }
        }
        precondition(sample(10001) == .unavailable && sample(0, height: 0) == .unavailable)
        precondition(sample(9400) == .bottom && sample(9352) == .middle)
        precondition(sample(49) == .top && sample(50) == .middle)
        precondition(sample(0, height: 300) == .bottom)
        let unstable = [sample(10001), sample(10008), sample(9400), sample(9399, viewport: 500),
                        sample(0, height: 0), sample(49), sample(51), sample(9400, viewport: 800)]
        for index in 0..<100000 { move(unstable[index % unstable.count]) }
        precondition(!history.browsing && history.revision == revision && pages == 0)

        phase(.interacting, .bottom)
        move(.unavailable)
        precondition(!history.browsing)
        move(.middle)
        precondition(history.browsing)
        history.apply([TranscriptEvent(id: "new", kind: "assistant", text: "New message")])
        precondition(history.pending == 1)
        phase(.decelerating, .middle)
        for index in 0..<100000 { move(unstable[index % unstable.count]) }
        phase(.idle, .bottom)
        precondition(pages == 1 && history.browsing && history.pending == 1)
        phase(.interacting, .middle)
        phase(.idle, .top)
        precondition(pages == 2)

        phase(.animating, .middle)
        move(.top)
        move(.bottom)
        phase(.idle, .bottom)
        precondition(history.browsing && history.pending == 1 && pages == 2)
        phase(.interacting, .middle, context: true)
        phase(.idle, .bottom, context: true)
        precondition(history.browsing && history.pending == 1)
        phase(.interacting, .middle)
        move(.bottom)
        phase(.idle, .bottom)
        precondition(!history.browsing && history.pending == 0 && history.items.last?.id == "new")

        phase(.interacting, .bottom)
        scroll.reset()
        move(.top)
        precondition(!history.browsing && pages == 2)
        phase(.interacting, .top)
        phase(.idle, .top)
        precondition(history.browsing && pages == 2)

        for geometryFirst in [false, true] {
            phase(.tracking, .middle)
            move(.middle)
            let before = pages
            if geometryFirst { move(.top) }
            move(.unavailable)
            precondition(pages == before)
            phase(.interacting, .top)
            precondition(pages == before + 1)
            move(.top)
            move(.middle)
            move(.top)
            phase(.idle, .top)
            phase(.interacting, .top)
            phase(.idle, .top)
            precondition(pages == before + 1)
        }
        print("Chat scroll passed 100000 passive samples, 100000 gesture samples, paging, search, follow and reset")
    }
}
